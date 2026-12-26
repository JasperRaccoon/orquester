//! Port of `@modelcontextprotocol/sdk/server/index.js`: the low-level server, where each request has a handler.
use crate::shared::protocol::{Capabilities, Protocol, ProtocolOptions, RequestHandler, RequestHandlerExtra, RequestOptions, merge_capabilities, method_of, request_handler};
use crate::shared::transport::Transport;
use crate::types::*;
use rt::json::{self, Value, truthy, truthy_opt};
use rt::{Error, Result};
use serde::Serialize;
use serde_json::json;
use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::ops::Deref;
use std::rc::Rc;

/// Options of `new Server` and `new McpServer`.
#[derive(Clone, Debug, Default)]
pub struct ServerOptions {
    /// `{ tools: { listChanged: true }, … }`; none by default. More with [`Server::register_capabilities`].
    pub capabilities: Option<ServerCapabilities>,
    /// How to use the server, told on `initialize`.
    pub instructions: Option<String>,
    pub protocol: ProtocolOptions,
}

struct State {
    info: Implementation,
    capabilities: RefCell<Value>,
    instructions: Option<String>,
    client_capabilities: RefCell<Option<ClientCapabilities>>,
    client_version: RefCell<Option<Implementation>>,
    oninitialized: RefCell<Option<Rc<dyn Fn()>>>,
    /// By session.
    logging_levels: RefCell<HashMap<Option<String>, LoggingLevel>>,
}

/// `Server`: answers `initialize` and `ping` by itself, the rest with the handlers it is given. What both sides have
/// (`close`, `request`, `notification`, `set_onclose`, …) is [`Protocol`]'s, which it derefs to.
pub struct Server {
    protocol: Rc<Protocol>,
    state: Rc<State>,
}
impl Deref for Server {
    type Target = Protocol;
    fn deref(&self) -> &Protocol {
        &self.protocol
    }
}
impl Server {
    /// `new Server(serverInfo, options)`.
    pub fn new(server_info: Implementation, options: ServerOptions) -> Rc<Self> {
        let capabilities = options.capabilities.unwrap_or_else(|| json!({}));
        let logging = truthy_opt(capabilities.get("logging"));
        let state = Rc::new(State {
            info: server_info,
            capabilities: RefCell::new(capabilities),
            instructions: options.instructions.filter(|i| !i.is_empty()),
            client_capabilities: RefCell::default(),
            client_version: RefCell::default(),
            oninitialized: RefCell::default(),
            logging_levels: RefCell::default(),
        });
        let server = Rc::new(Self { protocol: Protocol::new(state.clone(), options.protocol), state });
        let s = server.state.clone();
        server.answer(InitializeRequestSchema, move |request: InitializeRequest, _| {
            let result = s.initialize(request.params);
            async move { Ok(result) }
        });
        let s = server.state.clone();
        server.set_notification_handler(InitializedNotificationSchema, move |_| {
            let f = s.oninitialized.borrow().clone();
            if let Some(f) = f {
                f();
            }
            async { Ok(()) }
        });
        if logging {
            let s = server.state.clone();
            server.answer(SetLevelRequestSchema, move |request: SetLevelRequest, extra: RequestHandlerExtra| {
                let header = || extra.request_info.as_ref().and_then(|i| i.headers.get("mcp-session-id")).map(str::to_string);
                let session = extra.session_id.clone().filter(|s| !s.is_empty()).or_else(header).filter(|s| !s.is_empty());
                s.logging_levels.borrow_mut().insert(session, request.params.level);
                async { Ok(json!({})) }
            });
        }
        server
    }
    fn answer<S: SchemaOf, R: Serialize, F: Future<Output = Result<R>> + 'static>(&self, schema: S, f: impl Fn(S::Type, RequestHandlerExtra) -> F + 'static) {
        if let Some(method) = schema.schema().method() {
            self.protocol.insert_request_handler(method, request_handler(schema, f));
        }
    }

    /// Takes the transport for its own, starts it and answers what comes. The server lives as long as the transport does.
    pub async fn connect(self: &Rc<Self>, transport: Rc<dyn Transport>) -> Result<()> {
        self.protocol.connect_for(transport, self.clone()).await
    }
    /// Adds to what the server says it can do, before it is connected; an object in both is merged one level deep.
    pub fn register_capabilities(&self, capabilities: ServerCapabilities) -> Result<()> {
        if self.transport().is_some() {
            return Err(Error::new("Cannot register capabilities after connecting to transport"));
        }
        let mut own = self.state.capabilities.borrow_mut();
        *own = merge_capabilities(&own, &capabilities);
        Ok(())
    }
    /// As [`Protocol::set_request_handler`]; what a `tools/call` handler gives is read as a `CallToolResult`, and refused when
    /// it is none.
    pub fn set_request_handler<S, R, F>(&self, request_schema: S, handler: impl Fn(S::Type, RequestHandlerExtra) -> F + 'static) -> Result<()>
    where
        S: SchemaOf,
        R: Serialize,
        F: Future<Output = Result<R>> + 'static,
    {
        let method = method_of(request_schema.schema())?;
        self.state.assert_request_handler_capability(method)?;
        let handler = request_handler(request_schema, handler);
        self.protocol.insert_request_handler(method, if method == "tools/call" { checked(handler) } else { handler });
        Ok(())
    }
    /// `server.oninitialized = f`: the client has said it is ready.
    pub fn set_oninitialized(&self, f: impl Fn() + 'static) {
        *self.state.oninitialized.borrow_mut() = Some(Rc::new(f));
    }
    /// What the client said it can do, once it has initialized.
    pub fn get_client_capabilities(&self) -> Option<ClientCapabilities> {
        self.state.client_capabilities.borrow().clone()
    }
    /// The client's name and version, once it has initialized.
    pub fn get_client_version(&self) -> Option<Implementation> {
        self.state.client_version.borrow().clone()
    }
    pub async fn ping(&self) -> Result<EmptyResult> {
        self.request(Request::new("ping", None), EmptyResultSchema, RequestOptions::default()).await
    }
    /// `notifications/message`, unless the session asked for less; nothing when the server has no `logging` capability.
    pub async fn send_logging_message(&self, params: LoggingMessageNotificationParams, session_id: Option<&str>) -> Result<()> {
        if !self.state.can("logging") {
            return Ok(());
        }
        let least = self.state.logging_levels.borrow().get(&session_id.map(str::to_string)).copied();
        if least.is_some_and(|least| params.level < least) {
            return Ok(());
        }
        self.notification(Notification::new("notifications/message", json::to_value(&params))).await
    }
    pub async fn send_resource_updated(&self, uri: &str) -> Result<()> {
        self.notification(Notification::new("notifications/resources/updated", json!({ "uri": uri }))).await
    }
    pub async fn send_resource_list_changed(&self) -> Result<()> {
        self.notification(Notification::new("notifications/resources/list_changed", None)).await
    }
    pub async fn send_tool_list_changed(&self) -> Result<()> {
        self.notification(Notification::new("notifications/tools/list_changed", None)).await
    }
    pub async fn send_prompt_list_changed(&self) -> Result<()> {
        self.notification(Notification::new("notifications/prompts/list_changed", None)).await
    }
}
fn checked(handler: RequestHandler) -> RequestHandler {
    Rc::new(move |request, extra| {
        let as_task = json::get(&request, &["params", "task"]).is_some();
        let result = handler(request, extra);
        Box::pin(async move {
            let (schema, what) = match as_task {
                true => (CreateTaskResultSchema, "task creation"),
                false => (*CallToolResultSchema, "tools/call"),
            };
            let read = schema.safe_parse(&result.await?);
            read.map_err(|e| McpError::new(ErrorCode::InvalidParams, format!("Invalid {what} result: {}", Error::from(e).message())).into())
        })
    })
}

impl State {
    fn can(&self, what: &str) -> bool {
        truthy_opt(self.capabilities.borrow().get(what))
    }
    fn client_can(&self, path: &[&str]) -> bool {
        self.client_capabilities.borrow().as_ref().and_then(|c| json::get(c, path)).is_some_and(truthy)
    }
    fn initialize(&self, params: InitializeRequestParams) -> Value {
        let version = match SUPPORTED_PROTOCOL_VERSIONS.contains(&params.protocol_version.as_str()) {
            true => params.protocol_version,
            false => LATEST_PROTOCOL_VERSION.into(),
        };
        *self.client_capabilities.borrow_mut() = Some(params.capabilities);
        *self.client_version.borrow_mut() = Some(params.client_info);
        let mut result = json!({ "protocolVersion": version, "capabilities": *self.capabilities.borrow(), "serverInfo": self.info });
        if let (Some(text), Some(map)) = (&self.instructions, result.as_object_mut()) {
            map.insert("instructions".into(), text.clone().into());
        }
        result
    }
}
fn need(ok: bool, what: &str, method: &str) -> Result<()> {
    if ok { Ok(()) } else { Err(Error::new(format!("{what} (required for {method})"))) }
}
impl Capabilities for State {
    fn assert_capability_for_method(&self, method: &str) -> Result<()> {
        match method {
            "sampling/createMessage" => need(self.client_can(&["sampling"]), "Client does not support sampling", method),
            "elicitation/create" => need(self.client_can(&["elicitation"]), "Client does not support elicitation", method),
            "roots/list" => need(self.client_can(&["roots"]), "Client does not support listing roots", method),
            _ => Ok(()),
        }
    }
    fn assert_notification_capability(&self, method: &str) -> Result<()> {
        match method {
            "notifications/message" => need(self.can("logging"), "Server does not support logging", method),
            "notifications/resources/updated" | "notifications/resources/list_changed" => {
                need(self.can("resources"), "Server does not support notifying about resources", method)
            }
            "notifications/tools/list_changed" => need(self.can("tools"), "Server does not support notifying of tool list changes", method),
            "notifications/prompts/list_changed" => need(self.can("prompts"), "Server does not support notifying of prompt list changes", method),
            "notifications/elicitation/complete" => {
                need(self.client_can(&["elicitation", "url"]), "Client does not support URL elicitation", method)
            }
            _ => Ok(()),
        }
    }
    fn assert_request_handler_capability(&self, method: &str) -> Result<()> {
        match method {
            "completion/complete" => need(self.can("completions"), "Server does not support completions", method),
            "logging/setLevel" => need(self.can("logging"), "Server does not support logging", method),
            "prompts/get" | "prompts/list" => need(self.can("prompts"), "Server does not support prompts", method),
            "resources/list" | "resources/templates/list" | "resources/read" => need(self.can("resources"), "Server does not support resources", method),
            "tools/call" | "tools/list" => need(self.can("tools"), "Server does not support tools", method),
            "tasks/get" | "tasks/list" | "tasks/result" | "tasks/cancel" => need(self.can("tasks"), "Server does not support tasks capability", method),
            _ => Ok(()),
        }
    }
    fn assert_task_capability(&self, method: &str) -> Result<()> {
        let path = match method {
            "sampling/createMessage" => ["sampling", "createMessage"],
            "elicitation/create" => ["elicitation", "create"],
            _ => return need(self.client_can(&["tasks", "requests"]), "Client does not support task creation", method),
        };
        need(self.client_can(&["tasks", "requests"]), "Client does not support task creation", method)?;
        need(self.client_can(&["tasks", "requests", path[0], path[1]]), &format!("Client does not support task creation for {method}"), method)
    }
    fn assert_task_handler_capability(&self, method: &str) -> Result<()> {
        let own = self.capabilities.borrow();
        let has = |path: &[&str]| json::get(&own, path).is_some_and(truthy);
        need(has(&["tasks", "requests"]), "Server does not support task creation", method)?;
        let can = method != "tools/call" || has(&["tasks", "requests", "tools", "call"]);
        need(can, "Server does not support task creation for tools/call", method)
    }
}
