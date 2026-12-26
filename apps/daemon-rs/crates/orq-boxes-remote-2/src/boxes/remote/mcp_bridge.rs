//! Port of apps/daemon/src/boxes/remote/mcp-bridge.ts
//!
//! Box MCP bridge, the host side.
//!
//! A box chat's CLI runs every MCP server the owner configured, unless it is switched to "Run in box", as
//! `orq-agent mcp-bridge <serverId>`. That opens an `mcp-bridge` channel to the daemon; this handler finds the entry the agent host
//! registered for that box and server id (`agent_host/boxes/mcp_bridge_registry.rs`) and runs the REAL server here:
//!
//! - a **stdio** server is spawned on this machine with its own env (its secrets resolved here, in its process env only), its
//!   stdin/stdout piped to the channel; it is killed when the channel closes, and the channel ends when it exits;
//! - an **HTTP** server (on host loopback, or one whose headers are secrets) is reached from here: each newline-delimited JSON-RPC
//!   message from the box is sent through an MCP client transport carrying the headers, and every message it receives goes back down
//!   the channel. Orquester's own session tools ride this too, so their bearer never enters the box.
//!
//! Nothing here logs a message body, an env value or a header: a server's own stderr is counted, not forwarded.
use indexmap::IndexMap;
use orq_api_5::api_pkg::BoxChannelKind;
use orq_boxes_1::boxes::contracts::{BoxChannelHandler, BoxHub};
use rt::Result;
use rt::fetch::FetchFn;
use rt::json::{Map, Value};
use rt::process::{ChildProcess, SpawnOptions};
use std::rc::Rc;

/// Open bridge channels one box may hold at once. Each can be a process on this machine, and a box is untrusted: past this, a new
/// channel is refused (closed) until one of its own ends. Comfortably above real use: every chat's CLI opens one per configured
/// server.
pub const MCP_BRIDGE_MAX_CHANNELS_PER_BOX: usize = 64;

/// `(message, detail)`.
pub type McpBridgeLog = Rc<dyn Fn(&str, &Map<String, Value>)>;

/// The log of the bridges; a level left out is not logged.
#[derive(Clone, Default)]
pub struct McpBridgeLogger {
    pub info: Option<McpBridgeLog>,
    pub warn: Option<McpBridgeLog>,
}

/// `(command, args, options)`: `rt::process::spawn`'s shape.
pub type McpBridgeSpawn = Rc<dyn Fn(&str, &[String], SpawnOptions) -> Result<ChildProcess>>;

/// What the bridges use: [`Self::new`], then the optional fields.
#[derive(Clone, Default)]
pub struct McpBridgeDeps {
    /// `<appdir>`: where the registry lives.
    pub appdir: String,
    /// The environment a bridged stdio server starts from (its own env goes on top): the session PATH and HOME a terminal gets.
    /// Default: PATH, HOME, USER, LANG and TMPDIR of this process.
    pub base_env: Option<Rc<dyn Fn() -> IndexMap<String, String>>>,
    pub logger: McpBridgeLogger,
    /// Tests. Default `rt::process::spawn`.
    pub spawn: Option<McpBridgeSpawn>,
    /// Tests: the HTTP transport's fetch.
    pub fetch: Option<FetchFn>,
    /// Default [`MCP_BRIDGE_MAX_CHANNELS_PER_BOX`].
    pub max_channels_per_box: Option<usize>,
}
impl McpBridgeDeps {
    /// The defaults over `appdir`.
    pub fn new(appdir: impl Into<String>) -> Self {
        Self { appdir: appdir.into(), ..Default::default() }
    }
}

/// Register the `mcp-bridge` channel handler on the hub.
pub fn register_mcp_bridge(hub: &dyn BoxHub, deps: McpBridgeDeps) {
    hub.handle_channel(BoxChannelKind::McpBridge, mcp_bridge_channel_handler(deps));
}

/// The handler itself (public for tests and for a hub that registers handlers its own way).
pub fn mcp_bridge_channel_handler(deps: McpBridgeDeps) -> BoxChannelHandler {
    todo!()
}
