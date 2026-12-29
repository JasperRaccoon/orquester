//! Port of `@modelcontextprotocol/sdk/client/index.js`.
use crate::shared::protocol::{Capabilities, Protocol, RequestOptions};
use crate::shared::transport::Transport;
use crate::types::*;
use rt::json::{self, Value, truthy};
use rt::{Error, Result, spawn};
use serde_json::json;
use std::cell::RefCell;
use std::collections::HashSet;
use std::ops::Deref;
use std::rc::Rc;

/// Options of `new Client`.
#[derive(Clone, Default)]
pub struct ClientOptions {
    /// `{ roots: { listChanged: true }, … }`; none by default.
    pub capabilities: Option<ClientCapabilities>,
}

struct State {
    capabilities: Value,
    server_capabilities: RefCell<Option<ServerCapabilities>>,
    server_version: RefCell<Option<Implementation>>,
    instructions: RefCell<Option<String>>,
    /// Tools that only run as tasks.
    task_tools: RefCell<HashSet<String>>,
    /// Tools with an `outputSchema`.
    output_tools: RefCell<HashSet<String>>,
}

/// `Client`. What both sides have (`close`, `request`, `notification`, `set_request_handler`, `set_notification_handler`,
/// `set_onclose`, …) is [`Protocol`]'s, which it derefs to.
///
/// `call_tool` does not check `structured_content` against the tool's `outputSchema`, only that it is there; the daemon's
/// tools have none.
pub struct Client {
    protocol: Rc<Protocol>,
    state: Rc<State>,
    info: Implementation,
}
impl Deref for Client {
    type Target = Protocol;
    fn deref(&self) -> &Protocol {
        &self.protocol
    }
}
impl Client {
    /// `new Client(clientInfo, options)`.
    pub fn new(client_info: Implementation, options: ClientOptions) -> Rc<Self> {
        let state = Rc::new(State {
            capabilities: options.capabilities.unwrap_or_else(|| json!({})),
            server_capabilities: RefCell::default(),
            server_version: RefCell::default(),
            instructions: RefCell::default(),
            task_tools: RefCell::default(),
            output_tools: RefCell::default(),
        });
        let protocol = Protocol::new(state.clone());
        Rc::new(Self { protocol, state, info: client_info })
    }

    /// Takes the transport for its own, starts it and initializes; closes it when that fails. A transport that has a session
    /// already is only started.
    pub async fn connect(self: &Rc<Self>, transport: Rc<dyn Transport>) -> Result<()> {
        self.connect_with(transport, RequestOptions::default()).await
    }
    /// [`Client::connect`], with options for the `initialize` request.
    pub async fn connect_with(self: &Rc<Self>, transport: Rc<dyn Transport>, options: RequestOptions) -> Result<()> {
        self.protocol.connect_for(transport.clone(), self.clone()).await?;
        if transport.session_id().is_some() {
            return Ok(());
        }
        let initialized = self.initialize(&transport, options).await;
        if initialized.is_err() {
            let this = self.clone();
            spawn(async move { this.close().await }).detach();
        }
        initialized
    }
    async fn initialize(self: &Rc<Self>, transport: &Rc<dyn Transport>, options: RequestOptions) -> Result<()> {
        let params = json!({
            "protocolVersion": LATEST_PROTOCOL_VERSION,
            "capabilities": self.state.capabilities,
            "clientInfo": self.info,
        });
        let result: InitializeResult = self.request(Request::new("initialize", params), InitializeResultSchema, options).await?;
        if !SUPPORTED_PROTOCOL_VERSIONS.contains(&result.protocol_version.as_str()) {
            return Err(Error::new(format!("Server's protocol version is not supported: {}", result.protocol_version)));
        }
        *self.state.server_capabilities.borrow_mut() = Some(result.capabilities);
        *self.state.server_version.borrow_mut() = Some(result.server_info);
        transport.set_protocol_version(&result.protocol_version);
        *self.state.instructions.borrow_mut() = result.instructions;
        self.notification(Notification::new("notifications/initialized", None)).await
    }

    /// What the server said it can do, once initialized.
    pub fn get_server_capabilities(&self) -> Option<ServerCapabilities> {
        self.state.server_capabilities.borrow().clone()
    }
    /// The server's name and version, once initialized.
    pub fn get_server_version(&self) -> Option<Implementation> {
        self.state.server_version.borrow().clone()
    }
    /// How to use the server, if it said.
    pub fn get_instructions(&self) -> Option<String> {
        self.state.instructions.borrow().clone()
    }
    pub async fn ping(&self, options: RequestOptions) -> Result<EmptyResult> {
        self.request(Request::new("ping", None), EmptyResultSchema, options).await
    }
    pub async fn set_logging_level(&self, level: LoggingLevel, options: RequestOptions) -> Result<EmptyResult> {
        self.request(Request::new("logging/setLevel", json!({ "level": level })), EmptyResultSchema, options).await
    }
    /// `client.listTools({ cursor })`.
    pub async fn list_tools(&self, cursor: Option<&str>) -> Result<ListToolsResult> {
        self.list_tools_with(cursor.map(|c| json!({ "cursor": c })), RequestOptions::default()).await
    }
    /// `client.listTools(params, options)`.
    pub async fn list_tools_with(&self, params: Option<Value>, options: RequestOptions) -> Result<ListToolsResult> {
        let result = self.request(Request::new("tools/list", params), ListToolsResultSchema, options).await?;
        let needs_task = |t: &&Tool| t.execution.as_ref().and_then(|e| e.task_support.as_deref()) == Some("required");
        *self.state.task_tools.borrow_mut() = result.tools.iter().filter(needs_task).map(|t| t.name.clone()).collect();
        *self.state.output_tools.borrow_mut() = result.tools.iter().filter(|t| t.output_schema.is_some()).map(|t| t.name.clone()).collect();
        Ok(result)
    }
    /// `client.callTool({ name, arguments })`. A tool that failed answers with `is_error`; a refused request is an [`McpError`].
    pub async fn call_tool(&self, name: &str, arguments: Value) -> Result<CallToolResult> {
        let arguments = match arguments {
            Value::Object(map) => Some(map),
            _ => None,
        };
        self.call_tool_with(CallToolRequestParams { name: name.into(), arguments, ..CallToolRequestParams::default() }, RequestOptions::default()).await
    }
    /// `client.callTool(params, undefined, options)`.
    pub async fn call_tool_with(&self, params: CallToolRequestParams, options: RequestOptions) -> Result<CallToolResult> {
        let name = params.name.clone();
        if self.state.task_tools.borrow().contains(&name) {
            let text = format!("Tool \"{name}\" requires task-based execution. Use client.experimental.tasks.callToolStream() instead.");
            return Err(McpError::new(ErrorCode::InvalidRequest, text).into());
        }
        // In the order one writes them.
        let mut sent = json::Map::from_iter([("name".to_string(), params.name.into())]);
        let more = [("arguments", params.arguments.map(Value::Object)), ("_meta", params._meta.map(Value::Object)), ("task", params.task)];
        sent.extend(more.into_iter().filter_map(|(k, v)| Some((k.to_string(), v?))));
        let result = self.request(Request::new("tools/call", Value::Object(sent)), CallToolResultSchema, options).await?;
        if self.state.output_tools.borrow().contains(&name) && result.structured_content.is_none() && result.is_error != Some(true) {
            let text = format!("Tool {name} has an output schema but did not return structured content");
            return Err(McpError::new(ErrorCode::InvalidRequest, text).into());
        }
        Ok(result)
    }
    pub async fn send_roots_list_changed(&self) -> Result<()> {
        self.notification(Notification::new("notifications/roots/list_changed", None)).await
    }
}

impl State {
    fn can(&self, path: &[&str]) -> bool {
        json::get(&self.capabilities, path).is_some_and(truthy)
    }
}
fn need(ok: bool, what: &str, method: &str) -> Result<()> {
    if ok { Ok(()) } else { Err(Error::new(format!("{what} (required for {method})"))) }
}
impl Capabilities for State {
    fn assert_notification_capability(&self, method: &str) -> Result<()> {
        let ok = method != "notifications/roots/list_changed" || self.can(&["roots", "listChanged"]);
        need(ok, "Client does not support roots list changed notifications", method)
    }
    fn assert_request_handler_capability(&self, method: &str) -> Result<()> {
        let what = match method {
            "sampling/createMessage" => "sampling",
            "elicitation/create" => "elicitation",
            "roots/list" => "roots",
            "tasks/get" | "tasks/list" | "tasks/result" | "tasks/cancel" => "tasks",
            _ => return Ok(()),
        };
        need(self.can(&[what]), &format!("Client does not support {what} capability"), method)
    }
    fn assert_task_handler_capability(&self, method: &str) -> Result<()> {
        need(self.can(&["tasks", "requests"]), "Client does not support task creation", method)?;
        let ok = match method {
            "sampling/createMessage" => self.can(&["tasks", "requests", "sampling", "createMessage"]),
            "elicitation/create" => self.can(&["tasks", "requests", "elicitation", "create"]),
            _ => true,
        };
        need(ok, &format!("Client does not support task creation for {method}"), method)
    }
}
