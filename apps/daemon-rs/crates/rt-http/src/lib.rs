//! `node:http`, `node:https`, `undici` and `fetch`.
pub mod agent;
pub mod client;
mod common;
pub mod fetch;
mod glue;
mod incoming;
mod outgoing;
#[doc(hidden)]
pub mod parser;
pub mod server;
mod socket;
pub mod tls;
pub mod undici;
mod web_stream;

/// `node:http`.
pub mod http {
    pub use crate::agent::{Agent, AgentOptions, global_agent};
    pub use crate::client::{AgentChoice, ClientRequest, CreateConnection, RequestOptions, get, request, request_url};
    pub use crate::common::{
        HeaderValue, HeadersInit, HttpHeaders, METHODS, has_invalid_header_char, is_http_token, status_text, validate_header_name,
        validate_header_value,
    };
    pub use crate::incoming::{IncomingInit, IncomingMessage, WeakIncoming};
    pub use crate::outgoing::OutgoingMessage;
    pub use crate::parser::MAX_HEADER_SIZE;
    pub use crate::server::{Server, ServerOptions, ServerResponse, WeakServer, create_server, create_server_with};
    pub use crate::socket::{Socket, WeakSocket};
}
/// `node:https`, the client side.
pub mod https {
    pub use crate::agent::global_https_agent as global_agent;
    pub use crate::client::https_get as get;
    pub use crate::client::https_request as request;
    pub use crate::client::https_request_url as request_url;
    pub use crate::tls::TlsOptions;
}
#[cfg(test)]
mod http_test;
#[cfg(test)]
mod net_test;
#[cfg(test)]
mod tls_test;
#[cfg(test)]
mod web_api_test;
#[cfg(test)]
mod web_test;
