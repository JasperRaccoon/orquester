//! `@modelcontextprotocol/sdk` 1.29: the Model Context Protocol, both sides of it. The modules are those of the package:
//!
//! | `@modelcontextprotocol/sdk/…` | here |
//! | --- | --- |
//! | `server/mcp.js` | [`server::mcp`]: `McpServer`, `register_tool` |
//! | `server/index.js` | [`server`]: `Server` |
//! | `server/streamableHttp.js` | [`server::streamable_http`], [`server::web_standard_streamable_http`] |
//! | `client/index.js` | [`client`]: `Client` |
//! | `client/streamableHttp.js`, `client/sse.js` | [`client::streamable_http`], [`client::sse`] |
//! | `inMemory.js` | [`in_memory`] |
//! | `shared/*.js` | [`shared`]: `Transport`, `Protocol`, `ReadBuffer`, `serialize_message` |
//! | `types.js` | [`types`]: schemas, requests, results, `McpError` |
//!
//! ```no_run
//! # use mcp_sdk::{server::{ServerOptions, mcp::{McpServer, ToolConfig}, streamable_http::StreamableHTTPServerTransport}, types::*};
//! # use mcp_sdk::server::web_standard_streamable_http::StreamableHTTPServerTransportOptions;
//! # async fn f(req: rt::http::IncomingMessage, res: rt::http::ServerResponse, body: rt::json::Value) -> rt::Result<()> {
//! let server = McpServer::new(Implementation::new("orquester", "1.0.0"), ServerOptions::default());
//! server.register_tool("hello", ToolConfig::default(), |_args, _extra| async { Ok(CallToolResult::text("hi")) })?;
//! let options = StreamableHTTPServerTransportOptions { enable_json_response: true, ..Default::default() };
//! let transport = StreamableHTTPServerTransport::new(options);
//! server.connect(transport.clone()).await?;
//! transport.handle_request(&req, &res, Some(body)).await;
//! # Ok(()) }
//! ```
//!
//! Errors that come over the wire are [`types::McpError`] (`error.downcast_ref::<McpError>()`, or `error.prop("code")`).
//! Handlers take owned, typed parameters and give anything `Serialize`; the key order of what is sent is that of the SDK.
pub mod client;
pub mod eventsource_parser;
pub mod in_memory;
pub mod server;
pub mod shared;
pub mod types;
pub mod zod4;

#[cfg(test)]
mod client_transports_test;
#[cfg(test)]
mod http_test;
#[cfg(test)]
mod live_test;
#[cfg(test)]
mod shared_test;
#[cfg(test)]
mod testing;
#[cfg(test)]
mod transcripts_test;
#[cfg(test)]
mod types_test;
