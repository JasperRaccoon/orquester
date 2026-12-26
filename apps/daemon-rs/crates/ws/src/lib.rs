//! `ws` 8: WebSocket client and server, over `rt::http` and `rt::net`.
//!
//! Events are `on_x` and `once_x` methods, one per event; `off()` on what they return is `removeListener`. An `error`
//! nobody listens to goes to `rt::tick::uncaught`. After `close` there is no other event, and the listeners go.
//!
//! Not here, for the daemon has no use for it: `followRedirects` (a redirect is an unexpected response, as by default
//! in `ws`), `createWebSocketStream`, `Blob`s, `addEventListener` and `onmessage`, `binaryType` (a message is `Bytes`).
mod deflate;
mod headers;
mod receiver;
mod sender;
mod server;
mod websocket;

pub use deflate::{DeflateOptions, PerMessageDeflate, WindowBits};
pub use server::{HandleProtocols, ServerOptions, VerifyClient, VerifyDone, VerifyInfo, WebSocketServer};
pub use websocket::{ClientOptions, ReadyState, SendOptions, WeakWebSocket, WebSocket};

#[cfg(test)]
mod header_test;
#[cfg(test)]
mod life_test;
#[cfg(test)]
mod ws_test;
