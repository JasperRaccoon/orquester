//! `McpServerConfig`, and SDK MCP servers: servers in this process, bridged to the CLI over the control protocol.
use crate::transport::ProcessTransport;
use async_trait::async_trait;
use indexmap::IndexMap;
use mcp_sdk::server::Server;
use mcp_sdk::server::mcp::McpServer;
use mcp_sdk::shared::transport::{Callbacks, MessageExtraInfo, Transport, TransportSendOptions};
use mcp_sdk::types::JSONRPCMessage;
use rt::json::{self, Value};
use rt::promise::Deferred;
use rt::{Error, LocalBoxFuture, Result};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

/// `McpServerConfig`.
#[derive(Clone)]
pub enum McpServerConfig {
    /// A server the CLI starts or calls: `{ command, args?, env? }`, `{ type: "http" | "sse", url, headers? }`, …
    Process(Value),
    /// A server in this process.
    Sdk(McpSdkServerConfigWithInstance),
}
impl From<Value> for McpServerConfig {
    fn from(config: Value) -> Self {
        Self::Process(config)
    }
}
impl From<McpSdkServerConfigWithInstance> for McpServerConfig {
    fn from(config: McpSdkServerConfigWithInstance) -> Self {
        Self::Sdk(config)
    }
}
impl std::fmt::Debug for McpServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&json::stringify(self))
    }
}
impl Serialize for McpServerConfig {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Process(config) => config.serialize(s),
            Self::Sdk(config) => config.serialize(s),
        }
    }
}
/// JSON has no instance in it: whatever it is becomes a `Process`.
impl<'de> Deserialize<'de> for McpServerConfig {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Value::deserialize(d).map(Self::Process)
    }
}

/// `McpSdkServerConfigWithInstance`: `{ type: "sdk", name, instance, timeout? }`. The CLI knows the server by its key in
/// `mcp_servers`, not by `name`.
#[derive(Clone)]
pub struct McpSdkServerConfigWithInstance {
    pub name: String,
    /// Milliseconds a tool call may take.
    pub timeout: Option<i64>,
    pub instance: Rc<dyn SdkMcpInstance>,
}
impl McpSdkServerConfigWithInstance {
    /// `{ type: "sdk", name, instance }`.
    pub fn new(name: impl Into<String>, instance: Rc<dyn SdkMcpInstance>) -> Self {
        Self { name: name.into(), timeout: None, instance }
    }
}
impl Serialize for McpSdkServerConfigWithInstance {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut map = s.serialize_map(None)?;
        map.serialize_entry("type", "sdk")?;
        map.serialize_entry("name", &self.name)?;
        if let Some(timeout) = self.timeout {
            map.serialize_entry("timeout", &timeout)?;
        }
        map.end()
    }
}

/// The `instance` of an SDK MCP server: an [`McpServer`], a [`Server`], or anything that takes a transport.
pub trait SdkMcpInstance {
    /// `instance.connect(transport)`: called at once by `query()` and `setMcpServers`. When the query ends the transport
    /// closes (`onclose`); the server itself is the caller's.
    fn connect(self: Rc<Self>, transport: Rc<dyn Transport>) -> LocalBoxFuture<'static, Result<()>>;
}
impl SdkMcpInstance for McpServer {
    fn connect(self: Rc<Self>, transport: Rc<dyn Transport>) -> LocalBoxFuture<'static, Result<()>> {
        Box::pin(async move { McpServer::connect(&self, transport).await })
    }
}
impl SdkMcpInstance for Server {
    fn connect(self: Rc<Self>, transport: Rc<dyn Transport>) -> LocalBoxFuture<'static, Result<()>> {
        Box::pin(async move { Server::connect(&self, transport).await })
    }
}

/// `String(id)` of a message that has an id.
fn id_of(message: &Value) -> Option<String> {
    message.get("id").filter(|id| !id.is_null()).map(json::string)
}

/// The CLI's requests to one server that wait for its answer, by id. `None`: the query ended.
type Waiting = Rc<RefCell<HashMap<String, Deferred<Option<Value>>>>>;

/// The transport an SDK MCP server is connected to.
struct BridgeTransport {
    name: String,
    callbacks: Callbacks,
    process: Rc<ProcessTransport>,
    waiting: Waiting,
    closed: Cell<bool>,
}
#[async_trait(?Send)]
impl Transport for BridgeTransport {
    async fn start(&self) -> Result<()> {
        Ok(())
    }
    /// The answer to a request of the CLI goes back with that request; anything else goes as a request of its own.
    async fn send(&self, message: JSONRPCMessage, _options: TransportSendOptions) -> Result<()> {
        if self.closed.get() {
            return Err(Error::new("Transport is closed"));
        }
        let asked = id_of(&message).and_then(|id| self.waiting.borrow_mut().remove(&id));
        if let Some(asked) = asked {
            asked.resolve(Some(message));
            return Ok(());
        }
        self.process.write_json(&serde_json::json!({
            "type": "control_request",
            "request_id": rt::crypto::random_uuid(),
            "request": { "subtype": "mcp_message", "server_name": self.name, "message": message },
        }))
    }
    async fn close(&self) -> Result<()> {
        if !self.closed.replace(true) {
            self.callbacks.onclose();
        }
        Ok(())
    }
    fn callbacks(&self) -> &Callbacks {
        &self.callbacks
    }
}

struct Bridge {
    transport: Rc<BridgeTransport>,
    timeout: Option<i64>,
}

/// The SDK MCP servers of a query, by their key in `mcp_servers`.
pub(crate) struct Bridges {
    process: Rc<ProcessTransport>,
    all: RefCell<IndexMap<String, Bridge>>,
}
impl Bridges {
    pub fn new(process: Rc<ProcessTransport>) -> Rc<Self> {
        Rc::new(Self { process, all: RefCell::default() })
    }
    pub fn is_empty(&self) -> bool {
        self.all.borrow().is_empty()
    }
    pub fn names(&self) -> Vec<String> {
        self.all.borrow().keys().cloned().collect()
    }
    /// `(name, timeout)` of those with one.
    pub fn timeouts(&self) -> Vec<(String, i64)> {
        self.all.borrow().iter().filter_map(|(name, b)| Some((name.clone(), b.timeout.filter(|t| *t != 0)?))).collect()
    }
    /// Connects the server at once, without waiting for it; one that fails to is forgotten.
    pub fn connect(self: &Rc<Self>, name: &str, config: McpSdkServerConfigWithInstance) {
        let transport = Rc::new(BridgeTransport {
            name: name.into(),
            callbacks: Callbacks::default(),
            process: self.process.clone(),
            waiting: Waiting::default(),
            closed: Cell::new(false),
        });
        self.all.borrow_mut().insert(name.into(), Bridge { transport: transport.clone(), timeout: config.timeout });
        let connecting = config.instance.connect(transport.clone());
        let (bridges, name) = (self.clone(), name.to_string());
        rt::spawn(async move {
            if connecting.await.is_err() {
                // `initialize` names it all the same.
                rt::promise::tick().await;
                let mut all = bridges.all.borrow_mut();
                if all.get(&name).is_some_and(|b| Rc::ptr_eq(&b.transport, &transport)) {
                    all.shift_remove(&name);
                }
            }
        })
        .detach();
    }
    /// Closes the servers `keep` does not name.
    pub fn retain(&self, keep: impl Fn(&str) -> bool) {
        for name in self.names().into_iter().filter(|name| !keep(name)) {
            self.disconnect(&name);
        }
    }
    pub fn has(&self, name: &str) -> bool {
        self.all.borrow().contains_key(name)
    }
    fn disconnect(&self, name: &str) {
        let Some(Bridge { transport, .. }) = self.all.borrow_mut().shift_remove(name) else { return };
        let waiting = transport.waiting.take();
        rt::spawn(async move { transport.close().await }).detach();
        for asked in waiting.into_values() {
            asked.resolve(None);
        }
    }
    pub fn close(&self) {
        self.retain(|_| false);
    }
    /// An `mcp_message` of the CLI: what to answer it with. `None`: the query ended first.
    pub async fn receive(&self, request: &Value) -> Result<Option<Value>> {
        let name = json::get_str(request, &["server_name"]).unwrap_or_default();
        let transport = self.all.borrow().get(name).map(|b| b.transport.clone());
        let transport = transport.ok_or_else(|| Error::new(format!("SDK MCP server not found: {name}")))?;
        let Some(message) = request.get("message") else {
            return Err(Error::type_error("Cannot use 'in' operator to search for 'method' in undefined"));
        };
        let answer = match id_of(message) {
            Some(id) if message.get("method").is_some() => {
                let asked = Deferred::new();
                // One that takes the place of another leaves that one without an answer.
                let before = transport.waiting.borrow_mut().insert(id, asked.clone());
                transport.callbacks.onmessage(message.clone(), MessageExtraInfo::default());
                if let Some(before) = before {
                    before.resolve(None);
                }
                match asked.promise().await {
                    Some(answer) => answer,
                    None => return Ok(None),
                }
            }
            _ => {
                transport.callbacks.onmessage(message.clone(), MessageExtraInfo::default());
                serde_json::json!({ "jsonrpc": "2.0", "result": {}, "id": 0 })
            }
        };
        Ok(Some(serde_json::json!({ "mcp_response": answer })))
    }
}
