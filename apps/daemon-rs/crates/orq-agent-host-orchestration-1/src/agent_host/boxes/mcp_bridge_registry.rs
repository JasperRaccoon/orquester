//! Port of apps/daemon/src/agent-host/boxes/mcp-bridge-registry.ts
//!
//! Box MCP bridge: the per-box registry of bridged servers, shared by its two halves:
//!
//! - the AGENT HOST writes one entry per bridged server at a box launch: the server's real definition (command, args, cwd, env, or a
//!   URL and headers) with its secrets resolved ON THIS MACHINE; the box's CLI config names only `orq-agent mcp-bridge <serverId>`;
//! - the DAEMON's `mcp-bridge` channel handler (`boxes/remote/mcp_bridge.rs`) reads the entry the box's `orq-agent` names and runs
//!   the real server here.
//!
//! Files, not memory: the entry outlives a daemon restart (the box's CLI keeps running and its bridge reconnects), and the two halves
//! are two processes. `<appdir>/daemon/boxes/mcp-bridge/<boxId>/<serverId>.json`, the directories 0700 and each entry 0600, written
//! atomically. A box can only ever name the entries of its own directory, and a `serverId` is 24 random bytes.
use super::launch_info::string_record;
use indexmap::IndexMap;
use orq_agent_host_support_1::agent_host::store::files::replace_file;
use orq_config_3::config_pkg::boxes_dir;
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::{Error, Result, path, str16};
use serde::Serialize;
use serde_json::Value;

pub const MCP_BRIDGE_ENTRY_VERSION: i64 = 1;

/// A stdio server run on this machine, its stdio piped to the box. Serialises with `transport: "stdio"` first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(tag = "transport", rename = "stdio")]
pub struct McpBridgeStdioTarget {
    pub command: String,
    pub args: Vec<String>,
    /// Host path. Absent: the daemon user's home.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// The server's own env (secrets resolved here); layered over a minimal host env.
    pub env: IndexMap<String, String>,
}

rt::string_enum! {
    /// [`McpBridgeHttpTarget::transport`].
    pub enum McpBridgeHttpTransport { Http = "http", Sse = "sse" }
}

/// An HTTP MCP server reached from this machine (a loopback one, or one whose headers are secrets).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpBridgeHttpTarget {
    pub transport: McpBridgeHttpTransport,
    pub url: String,
    pub headers: IndexMap<String, String>,
    /// Host path. Its token is sent as every request's `Authorization`, read anew each time ([`read_bearer_token_file`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bearer_token_file: Option<String>,
}

/// The real server behind a bridge.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum McpBridgeTarget {
    Stdio(McpBridgeStdioTarget),
    Http(McpBridgeHttpTarget),
}

/// One entry file. Read back with [`parse_mcp_bridge_entry`] only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpBridgeEntry {
    /// [`MCP_BRIDGE_ENTRY_VERSION`].
    pub version: i64,
    pub box_id: String,
    pub server_id: String,
    /// The server's config name, for logs and the bridge's own errors.
    pub name: String,
    /// The chat that registered it (its launch removes it at the session's end).
    pub thread_id: String,
    pub target: McpBridgeTarget,
    pub created_at: String,
}

/// Whether `value` is spelled like a server id (TS's `unknown` argument: anything but a string is not one).
pub fn is_mcp_bridge_id(value: &str) -> bool {
    rt::re!(r"^[A-Za-z0-9_-]{8,128}$").test(value)
}

/// A fresh, unguessable server id.
pub fn new_mcp_bridge_server_id() -> String {
    rt::base64::encode_url(rt::crypto::random_bytes(24))
}

fn mcp_bridge_dir(appdir: &str) -> String {
    path::join(&[&boxes_dir(appdir), "mcp-bridge"])
}

/// The directory of a box's entries. `Err` ("Not a box id.") for an id that is not one path segment.
pub fn mcp_bridge_box_dir(appdir: &str, box_id: &str) -> Result<String> {
    // One path segment, never `.`/`..`: a box id names a directory.
    if !rt::re!(r"^[A-Za-z0-9._-]{1,128}$").test(box_id) || rt::re!(r"^\.+$").test(box_id) {
        return Err(Error::new("Not a box id."));
    }
    Ok(path::join(&[&mcp_bridge_dir(appdir), box_id]))
}

fn entry_path(appdir: &str, box_id: &str, server_id: &str) -> Result<String> {
    if !is_mcp_bridge_id(server_id) {
        return Err(Error::new("Not an MCP bridge server id."));
    }
    Ok(path::join(&[&mcp_bridge_box_dir(appdir, box_id)?, &format!("{server_id}.json")]))
}

/// An entry read back from disk, field-wise; `None` for anything else.
pub fn parse_mcp_bridge_entry(value: &Value) -> Option<McpBridgeEntry> {
    let value = value.as_object()?;
    if value.get("version").and_then(rt::json::num) != Some(MCP_BRIDGE_ENTRY_VERSION as f64) {
        return None;
    }
    let string = |key: &str| value.get(key).and_then(Value::as_str);
    let box_id = string("boxId")?;
    let server_id = string("serverId").filter(|id| is_mcp_bridge_id(id))?;
    let (name, thread_id) = (string("name")?, string("threadId")?);
    let target = value.get("target")?.as_object()?;
    let field = |key: &str| target.get(key).and_then(Value::as_str);
    let transport = field("transport")?;
    let parsed = if transport == "stdio" {
        McpBridgeTarget::Stdio(McpBridgeStdioTarget {
            command: field("command").filter(|command| !command.is_empty())?.to_owned(),
            args: target.get("args").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect(),
            cwd: field("cwd").filter(|cwd| !cwd.is_empty()).map(str::to_owned),
            env: string_record(target.get("env")),
        })
    } else {
        McpBridgeTarget::Http(McpBridgeHttpTarget {
            transport: McpBridgeHttpTransport::from_name(transport)?,
            url: field("url").filter(|url| rt::re!(r"^https?:\/\/", "i").test(url))?.to_owned(),
            headers: string_record(target.get("headers")),
            bearer_token_file: field("bearerTokenFile").filter(|file| path::is_absolute(file)).map(str::to_owned),
        })
    };
    Some(McpBridgeEntry {
        version: MCP_BRIDGE_ENTRY_VERSION,
        box_id: box_id.to_owned(),
        server_id: server_id.to_owned(),
        name: name.to_owned(),
        thread_id: thread_id.to_owned(),
        target: parsed,
        created_at: string("createdAt").unwrap_or_default().to_owned(),
    })
}

/// Grok refuses a larger token file.
const BEARER_TOKEN_FILE_MAX_BYTES: usize = 16 * 1024;

/// The token `path` holds, or why it holds no usable one.
pub async fn read_bearer_token_file(path: &str) -> std::result::Result<String, String> {
    let content = fs::read_file(path).await.map_err(|error| error.code().unwrap_or("the file cannot be read").to_owned())?;
    let decoded = String::from_utf8_lossy(&content);
    let token = str16::trim(&decoded);
    if content.len() <= BEARER_TOKEN_FILE_MAX_BYTES && rt::re!(r"^[\x20-\x7e]+$").test(token) {
        return Ok(token.to_owned());
    }
    Err("the file holds no usable token".to_owned())
}

/// Write one entry (0600, atomic, in a 0700 directory).
pub async fn write_mcp_bridge_entry(appdir: &str, entry: &McpBridgeEntry) -> Result<()> {
    let dir = mcp_bridge_box_dir(appdir, &entry.box_id)?;
    fs::mkdir(&dir, MkdirOptions::RECURSIVE.mode(0o700)).await?;
    replace_file(&entry_path(appdir, &entry.box_id, &entry.server_id)?, &rt::json::stringify(entry)).await
}

/// The entry a box names, or `None` (unknown id, another box's, unreadable).
pub async fn read_mcp_bridge_entry(appdir: &str, box_id: &str, server_id: &str) -> Option<McpBridgeEntry> {
    if !is_mcp_bridge_id(server_id) {
        return None;
    }
    let path = entry_path(appdir, box_id, server_id).ok()?;
    let text = fs::read_file_to_string(&path).await.ok()?;
    let entry = parse_mcp_bridge_entry(&rt::json::parse(&text).ok()?)?;
    (entry.box_id == box_id && entry.server_id == server_id).then_some(entry)
}

/// Remove entries (a launch's own, at its session's end). Missing ones are fine; `Err` only for a bad box id.
pub async fn remove_mcp_bridge_entries(appdir: &str, box_id: &str, server_ids: &[String]) -> Result<()> {
    let ids = server_ids.iter().filter(|id| is_mcp_bridge_id(id));
    let paths = ids.map(|id| entry_path(appdir, box_id, id)).collect::<Result<Vec<_>>>()?;
    rt::promise::all_settled(paths.into_iter().map(|path| async move {
        let _ = fs::rm(&path, RmOptions::FORCE).await;
    }))
    .await;
    Ok(())
}

/// Remove every box's entries.
pub async fn clear_mcp_bridge_entries(appdir: &str) -> Result<()> {
    fs::rm(&mcp_bridge_dir(appdir), RmOptions::RECURSIVE_FORCE).await
}
