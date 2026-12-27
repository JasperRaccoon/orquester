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
use mcp_sdk::client::sse::{SSEClientTransport, SSEClientTransportOptions};
use mcp_sdk::client::streamable_http::{StreamableHTTPClientTransport, StreamableHTTPClientTransportOptions};
use mcp_sdk::shared::stdio::{ReadBuffer, serialize_message};
use mcp_sdk::shared::transport::Transport;
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_bridge_registry::{
    McpBridgeEntry, McpBridgeHttpTarget, McpBridgeHttpTransport, McpBridgeStdioTarget, McpBridgeTarget, read_mcp_bridge_entry,
};
use orq_api_5::api_pkg::{BoxChannelKind, BoxChannelSpec};
use orq_boxes_1::boxes::contracts::{BoxChannelHandler, BoxHub};
use rt::fetch::{FetchFn, RequestInit};
use rt::http::HttpHeaders;
use rt::json::{Map, Value};
use rt::process::{ChildProcess, SIGKILL, SIGTERM, SpawnOptions};
use rt::stream::Duplex;
use rt::time::set_timeout;
use rt::url::Url;
use rt::{Env, Result};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

/// SIGTERM, then SIGKILL this long after, for a bridged stdio server whose channel closed.
const MCP_BRIDGE_KILL_GRACE_MS: i64 = 2_000;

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
fn log(level: &Option<McpBridgeLog>, message: &str, detail: Value) {
    if let (Some(log), Value::Object(detail)) = (level, detail) {
        log(message, &detail);
    }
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

fn default_base_env() -> Env {
    let keys = ["PATH", "HOME", "USER", "LOGNAME", "LANG", "LC_ALL", "TMPDIR", "SHELL"];
    keys.iter().filter_map(|key| Some(((*key).to_owned(), rt::env::get(key)?))).collect()
}

/// Register the `mcp-bridge` channel handler on the hub.
pub fn register_mcp_bridge(hub: &dyn BoxHub, deps: McpBridgeDeps) {
    hub.handle_channel(BoxChannelKind::McpBridge, mcp_bridge_channel_handler(deps));
}

/// The handler itself (public for tests and for a hub that registers handlers its own way).
pub fn mcp_bridge_channel_handler(deps: McpBridgeDeps) -> BoxChannelHandler {
    let max = deps.max_channels_per_box.unwrap_or(MCP_BRIDGE_MAX_CHANNELS_PER_BOX);
    // Box id → its open bridge channels, counted from the open (before any lookup or spawn).
    let open: Rc<RefCell<HashMap<String, usize>>> = Rc::default();
    let deps = Rc::new(deps);
    Rc::new(move |context, spec, stream| {
        let BoxChannelSpec::McpBridge { server_id } = spec else {
            stream.destroy();
            return Ok(());
        };
        let box_id = context.box_id;
        let held = open.borrow().get(&box_id).copied().unwrap_or(0);
        if held >= max {
            log(&deps.logger.warn, "boxes: an MCP bridge was refused: the box holds too many open bridges", json!({ "boxId": box_id, "open": held }));
            stream.destroy();
            return Ok(());
        }
        open.borrow_mut().insert(box_id.clone(), held + 1);
        let counted = Cell::new(true);
        let (count, counted_box) = (open.clone(), box_id.clone());
        let release = Rc::new(move || {
            if !counted.replace(false) {
                return;
            }
            let mut open = count.borrow_mut();
            match open.get(&counted_box).copied().unwrap_or(1) - 1 {
                0 => _ = open.remove(&counted_box),
                left => _ = open.insert(counted_box.clone(), left),
            }
        });
        // `close` follows every end of the channel (destroyed, or both sides ended).
        let on_close = release.clone();
        stream.once_close(move || on_close());
        if stream.destroyed() {
            release();
        }
        let deps = deps.clone();
        rt::spawn(async move {
            let Some(entry) = read_mcp_bridge_entry(&deps.appdir, &box_id, &server_id).await else {
                log(&deps.logger.warn, "boxes: an MCP bridge named an unknown server", json!({ "boxId": box_id }));
                stream.destroy();
                return;
            };
            let bridged = match &entry.target {
                McpBridgeTarget::Stdio(target) => {
                    bridge_stdio(&entry, target, &stream, &deps);
                    Ok(())
                }
                McpBridgeTarget::Http(target) => bridge_http(&entry, target, &stream, &deps).await,
            };
            if let Err(error) = bridged {
                log(&deps.logger.warn, "boxes: an MCP bridge failed", json!({ "boxId": box_id, "error": error.message() }));
                stream.destroy();
            }
        })
        .detach();
        Ok(())
    })
}

/// Run the stdio server here and pipe it to the channel; either side ending ends the other.
fn bridge_stdio(entry: &McpBridgeEntry, target: &McpBridgeStdioTarget, stream: &Duplex, deps: &McpBridgeDeps) {
    let mut env = deps.base_env.as_ref().map_or_else(default_base_env, |base_env| base_env());
    env.extend(target.env.clone());
    let options = SpawnOptions { cwd: target.cwd.clone().or_else(|| env.get("HOME").cloned()), env: Some(env), ..Default::default() };
    let spawned = match &deps.spawn {
        Some(spawn) => spawn(&target.command, &target.args, options),
        None => rt::process::spawn(&target.command, &target.args, options),
    };
    let detail = json!({ "boxId": entry.box_id, "server": entry.name });
    let detail_with = move |more: Value| {
        let mut detail = detail.clone();
        if let Value::Object(detail) = &mut detail {
            rt::json::spread(detail, &more);
        }
        detail
    };
    let child = match spawned {
        Ok(child) => child,
        Err(error) => {
            log(&deps.logger.warn, "boxes: a bridged MCP server could not start", detail_with(json!({ "error": error.message() })));
            stream.destroy();
            return;
        }
    };
    let exited = Rc::new(Cell::new(false));
    let stderr_lines = Rc::new(Cell::new(0));
    if let Some(stderr) = &child.stderr {
        let lines = stderr_lines.clone();
        stderr.on_data(move |chunk| lines.set(lines.get() + chunk.iter().filter(|byte| **byte == b'\n').count()));
    }
    // The child's listeners do not keep the channel, whose own keep the child.
    let (weak, warn, failed) = (stream.downgrade(), deps.logger.warn.clone(), detail_with.clone());
    child.on_error(move |error| {
        log(&warn, "boxes: a bridged MCP server failed", failed(json!({ "error": error.message() })));
        if let Some(stream) = weak.upgrade() {
            stream.destroy();
        }
    });
    let (weak, info, ended) = (stream.downgrade(), deps.logger.info.clone(), exited.clone());
    child.on_exit(move |code, signal| {
        ended.set(true);
        let detail = json!({ "code": code, "signal": signal.map(|signal| signal.name()), "stderrLines": stderr_lines.get() });
        log(&info, "boxes: a bridged MCP server exited", detail_with(detail));
        if let Some(stream) = weak.upgrade() {
            stream.end();
        }
    });
    if let Some(stdout) = &child.stdout {
        stdout.pipe_no_end(stream);
    }
    if let Some(stdin) = &child.stdin {
        stdin.on_error(|_| {});
        stream.pipe(stdin);
    }
    let stop = Rc::new(move || {
        if exited.get() {
            return;
        }
        child.kill(SIGTERM);
        let (child, exited) = (child.clone(), exited.clone());
        set_timeout(MCP_BRIDGE_KILL_GRACE_MS, move || {
            if !exited.get() {
                child.kill(SIGKILL);
            }
        })
        .unref();
    });
    let on_error = stop.clone();
    stream.once_close(move || stop());
    stream.once_error(move |_| on_error());
}

/// Relay newline-delimited JSON-RPC between the channel and an HTTP MCP server reached from here.
async fn bridge_http(entry: &McpBridgeEntry, target: &McpBridgeHttpTarget, stream: &Duplex, deps: &McpBridgeDeps) -> Result<()> {
    let headers: HttpHeaders = target.headers.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
    let request_init = RequestInit { headers: headers.into(), ..Default::default() };
    let url = Url::parse(&target.url)?;
    let fetch = deps.fetch.clone();
    let transport: Rc<dyn Transport> = match target.transport {
        McpBridgeHttpTransport::Sse => SSEClientTransport::new(url, SSEClientTransportOptions { request_init, fetch }),
        McpBridgeHttpTransport::Http => {
            StreamableHTTPClientTransport::new(url, StreamableHTTPClientTransportOptions { request_init, fetch, ..Default::default() })
        }
    };
    let closed = Rc::new(Cell::new(false));
    // The transport's callbacks do not keep the channel, whose listeners keep the transport.
    let (ended, weak_transport, weak) = (closed.clone(), Rc::downgrade(&transport), stream.downgrade());
    let close: Rc<dyn Fn()> = Rc::new(move || {
        if ended.replace(true) {
            return;
        }
        if let Some(transport) = weak_transport.upgrade() {
            rt::spawn(async move { _ = transport.close().await }).detach();
        }
        if let Some(stream) = weak.upgrade() {
            stream.end();
        }
    });
    let (ended, weak_transport, weak) = (closed.clone(), Rc::downgrade(&transport), stream.downgrade());
    transport.callbacks().set_onmessage(move |message, _| {
        // The version an `initialize` answer settles, which the HTTP transport then sends as a header.
        let answer = rt::json::to_value(&message);
        if let (Some(version), Some(transport)) = (rt::json::get_str(&answer, &["result", "protocolVersion"]), weak_transport.upgrade()) {
            transport.set_protocol_version(version);
        }
        if let (false, Some(stream)) = (ended.get(), weak.upgrade()) {
            stream.write(serialize_message(&message));
        }
    });
    let (box_id, server) = (entry.box_id.clone(), entry.name.clone());
    let warn_with = {
        let warn = deps.logger.warn.clone();
        move |message: &str, error: &str| log(&warn, message, json!({ "boxId": box_id, "server": server, "error": error }))
    };
    let warn = warn_with.clone();
    transport.callbacks().set_onerror(move |error| warn("boxes: a bridged HTTP MCP server failed a request", error.message()));
    let on_close = close.clone();
    transport.callbacks().set_onclose(move || on_close());
    transport.start().await?;

    let buffer = ReadBuffer::new();
    let (weak, server) = (stream.downgrade(), entry.name.clone());
    stream.on_data(move |chunk| {
        buffer.append(chunk);
        loop {
            // One line that is not JSON-RPC: dropped, as a stdio server would answer nothing to it.
            let Ok(message) = buffer.read_message() else { continue };
            let Some(message) = message else { break };
            let (transport, closed, weak, warn, server) = (transport.clone(), closed.clone(), weak.clone(), warn_with.clone(), server.clone());
            rt::spawn(async move {
                let Value::Object(mut sent) = rt::json::to_value(&message) else { return };
                let Err(error) = transport.send(message, Default::default()).await else { return };
                warn("boxes: a bridged HTTP MCP request could not be sent", error.message());
                // A request that cannot be sent must still be answered, or the box's CLI waits forever.
                let Some(id) = sent.remove("id").filter(|id| id.is_string() || id.is_number()) else { return };
                if let (false, Some(stream)) = (closed.get(), weak.upgrade()) {
                    let message = format!("The MCP server \"{server}\" could not be reached from Orquester.");
                    let answer = json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32603, "message": message } });
                    stream.write(rt::json::stringify(&answer) + "\n");
                }
            })
            .detach();
        }
    });
    let (on_end, on_error) = (close.clone(), close.clone());
    stream.once_end(move || on_end());
    stream.once_close(move || close());
    stream.once_error(move |_| on_error());
    Ok(())
}

#[cfg(test)]
#[path = "mcp_bridge_test.rs"]
mod mcp_bridge_test;
