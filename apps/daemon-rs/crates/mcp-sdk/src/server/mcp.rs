//! Port of `@modelcontextprotocol/sdk/server/mcp.js`: a server whose tools are registered one by one.
use crate::server::{Server, ServerOptions};
use crate::shared::protocol::RequestHandlerExtra;
use crate::shared::tool_name_validation::validate_and_warn_tool_name;
use crate::shared::transport::Transport;
use crate::types::*;
use indexmap::IndexMap;
use rt::json::{self, Map, Value, truthy_opt};
use rt::promise::after_microtasks;
use rt::{Error, LocalBoxFuture, Result, spawn};
use serde::Serialize;
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::{Rc, Weak};
use zod::mcp::{normalize_object_schema, object_from_shape, to_json_schema_compat, tool_input_schema};
use zod::{PipeStrategy, Schema, ZodRawShape};

/// What a tool does: the arguments as its schema gives them (`null` when it has none), and the request.
pub type ToolCallback = Rc<dyn Fn(Value, RequestHandlerExtra) -> LocalBoxFuture<'static, Result<Value>>>;
/// `async (args, extra) => …` as a [`ToolCallback`]; the result is any object that serialises, a [`CallToolResult`] or another.
pub fn tool_callback<R, F>(f: impl Fn(Value, RequestHandlerExtra) -> F + 'static) -> ToolCallback
where
    R: Serialize,
    F: Future<Output = Result<R>> + 'static,
{
    let f = Rc::new(f);
    Rc::new(move |args, extra| {
        let f = f.clone();
        Box::pin(async move { f(args, extra).await.map(|r| json::to_value(&r)) })
    })
}

/// What `registerTool` takes about a tool.
#[derive(Clone, Default)]
pub struct ToolConfig {
    pub title: Option<String>,
    pub description: Option<String>,
    /// An object schema, or a shape through [`zod::mcp::object_from_shape`]. A schema that is no object is listed as an object
    /// without properties, and still checks the arguments.
    pub input_schema: Option<Schema>,
    /// What `structured_content` is to be; the same way.
    pub output_schema: Option<Schema>,
    pub annotations: Option<ToolAnnotations>,
    pub _meta: Option<Meta>,
}

type Tools = Rc<RefCell<IndexMap<String, Rc<RegisteredTool>>>>;

/// `McpServer`.
pub struct McpServer {
    /// The low-level server, for handlers of one's own and what else it has.
    pub server: Rc<Server>,
    tools: Tools,
    listed: Cell<bool>,
}
impl McpServer {
    /// `new McpServer(serverInfo, options)`.
    pub fn new(server_info: Implementation, options: ServerOptions) -> Rc<Self> {
        Rc::new(Self { server: Server::new(server_info, options), tools: Tools::default(), listed: Cell::new(false) })
    }
    /// Takes the transport for its own, starts it and answers what comes. The server lives as long as the transport does, so
    /// a handler may hold a `Weak` of it.
    pub async fn connect(self: &Rc<Self>, transport: Rc<dyn Transport>) -> Result<()> {
        self.server.connect_for(transport, self.clone()).await
    }
    pub async fn close(&self) -> Result<()> {
        self.server.close().await
    }
    /// Whether a transport is there.
    pub fn is_connected(&self) -> bool {
        self.server.transport().is_some()
    }
    /// Tells the client its tools are others now, if there is one.
    pub fn send_tool_list_changed(&self) {
        send_tool_list_changed(&self.server);
    }
    /// As [`Server::send_logging_message`].
    pub async fn send_logging_message(&self, params: LoggingMessageNotificationParams, session_id: Option<&str>) -> Result<()> {
        self.server.send_logging_message(params, session_id).await
    }

    /// Adds a tool. The first one adds the `tools` capability and the handlers of `tools/list` and `tools/call`, so it fails
    /// once connected unless there was one before; it also fails when the name is taken.
    pub fn register_tool<R, F>(&self, name: &str, config: ToolConfig, cb: impl Fn(Value, RequestHandlerExtra) -> F + 'static) -> Result<Rc<RegisteredTool>>
    where
        R: Serialize,
        F: Future<Output = Result<R>> + 'static,
    {
        if self.tools.borrow().contains_key(name) {
            return Err(Error::new(format!("Tool {name} is already registered")));
        }
        validate_and_warn_tool_name(name);
        let tool = Rc::new_cyclic(|this| RegisteredTool {
            this: this.clone(),
            name: name.into(),
            tools: Rc::downgrade(&self.tools),
            server: Rc::downgrade(&self.server),
            state: RefCell::new(config),
            handler: RefCell::new(tool_callback(cb)),
            enabled: Cell::new(true),
        });
        self.tools.borrow_mut().insert(name.into(), tool.clone());
        self.set_tool_request_handlers()?;
        self.send_tool_list_changed();
        Ok(tool)
    }
    fn set_tool_request_handlers(&self) -> Result<()> {
        if self.listed.get() {
            return Ok(());
        }
        self.server.assert_can_set_request_handler("tools/list")?;
        self.server.assert_can_set_request_handler("tools/call")?;
        self.server.register_capabilities(json!({ "tools": { "listChanged": true } }))?;
        let tools = self.tools.clone();
        self.server.set_request_handler(ListToolsRequestSchema, move |_, _| {
            let mut list = Map::from_iter(tools.borrow().iter().filter(|(_, t)| t.enabled()).map(|(name, t)| (name.clone(), t.definition(name))));
            json::order_keys(&mut list);
            let list: Vec<Value> = list.into_iter().map(|(_, tool)| tool).collect();
            async move { Ok(json!({ "tools": list })) }
        })?;
        let tools = self.tools.clone();
        self.server.set_request_handler(CallToolRequestSchema, move |request, extra| {
            let tool = tools.borrow().get(&request.params.name).cloned();
            async move {
                match call(tool, request.params, extra).await {
                    Err(e) if e.downcast_ref::<McpError>().is_some_and(|e| e.code == ErrorCode::UrlElicitationRequired) => Err(e),
                    Err(e) => Ok(json::to_value(&CallToolResult::error(e.message()))),
                    ok => ok,
                }
            }
        })?;
        self.listed.set(true);
        Ok(())
    }
}
fn send_tool_list_changed(server: &Rc<Server>) {
    if server.transport().is_some() {
        let server = server.clone();
        spawn(async move { server.send_tool_list_changed().await }).detach();
    }
}
async fn call(tool: Option<Rc<RegisteredTool>>, params: CallToolRequestParams, extra: RequestHandlerExtra) -> Result<Value> {
    let name = params.name;
    let refuse = |text: String| -> Error { McpError::new(ErrorCode::InvalidParams, text).into() };
    let tool = tool.ok_or_else(|| refuse(format!("Tool {name} not found")))?;
    if !tool.enabled() {
        return Err(refuse(format!("Tool {name} disabled")));
    }
    let input = tool.state.borrow().input_schema.clone();
    let args = match input {
        None => Value::Null,
        Some(schema) => {
            let arguments = params.arguments.map(Value::Object);
            schema.safe_parse_async(arguments.as_ref()).await.map_err(|e| {
                refuse(format!("Input validation error: Invalid arguments for tool {name}: {}", e.message()))
            })?
        }
    };
    // The promises of the validation: whatever needs none is answered first.
    after_microtasks(4).await;
    let handler = tool.handler.borrow().clone();
    let result = handler(args, extra).await?;
    let output = tool.state.borrow().output_schema.clone();
    let (Some(schema), None, Some(_)) = (output, &params.task, result.get("content")) else { return Ok(result) };
    if truthy_opt(result.get("isError")) {
        return Ok(result);
    }
    let content = result.get("structuredContent").filter(|c| json::truthy(c)).ok_or_else(|| {
        refuse(format!("Output validation error: Tool {name} has an output schema but no structured content was provided"))
    })?;
    schema.safe_parse_async(content).await.map_err(|e| {
        refuse(format!("Output validation error: Invalid structured content for tool {name}: {}", e.message()))
    })?;
    Ok(result)
}

/// A tool as it is registered; each change tells the client that the list is another.
pub struct RegisteredTool {
    this: Weak<Self>,
    /// The first one it had: the only one a new name replaces.
    name: String,
    tools: Weak<RefCell<IndexMap<String, Rc<RegisteredTool>>>>,
    server: Weak<Server>,
    state: RefCell<ToolConfig>,
    handler: RefCell<ToolCallback>,
    enabled: Cell<bool>,
}
/// What `registeredTool.update` changes: the fields that are there.
#[derive(Clone, Default)]
pub struct ToolUpdates {
    /// Another name; `Some(None)` takes the tool away.
    pub name: Option<Option<String>>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub params_schema: Option<ZodRawShape>,
    pub output_schema: Option<ZodRawShape>,
    pub annotations: Option<ToolAnnotations>,
    pub _meta: Option<Meta>,
    /// Made with [`tool_callback`].
    pub callback: Option<ToolCallback>,
    pub enabled: Option<bool>,
}
impl RegisteredTool {
    /// What it was registered with, as it is now.
    pub fn config(&self) -> ToolConfig {
        self.state.borrow().clone()
    }
    pub fn enabled(&self) -> bool {
        self.enabled.get()
    }
    /// It is listed and can be called again.
    pub fn enable(&self) {
        self.update(ToolUpdates { enabled: Some(true), ..ToolUpdates::default() });
    }
    /// It is not listed, and refuses to be called.
    pub fn disable(&self) {
        self.update(ToolUpdates { enabled: Some(false), ..ToolUpdates::default() });
    }
    pub fn remove(&self) {
        self.update(ToolUpdates { name: Some(None), ..ToolUpdates::default() });
    }
    pub fn update(&self, updates: ToolUpdates) {
        if let Some(name) = updates.name.filter(|n| n.as_ref() != Some(&self.name)) {
            if let Some(name) = &name {
                validate_and_warn_tool_name(name);
            }
            if let Some(tools) = self.tools.upgrade() {
                let mut tools = tools.borrow_mut();
                tools.shift_remove(&self.name);
                if let (Some(name), Some(this)) = (name.filter(|n| !n.is_empty()), self.this.upgrade()) {
                    tools.insert(name, this);
                }
            }
        }
        {
            let mut state = self.state.borrow_mut();
            state.title = updates.title.or(state.title.take());
            state.description = updates.description.or(state.description.take());
            state.input_schema = updates.params_schema.map(|s| object_from_shape(&s)).or(state.input_schema.take());
            state.output_schema = updates.output_schema.map(|s| object_from_shape(&s)).or(state.output_schema.take());
            state.annotations = updates.annotations.or(state.annotations.take());
            state._meta = updates._meta.or(state._meta.take());
        }
        if let Some(callback) = updates.callback {
            *self.handler.borrow_mut() = callback;
        }
        if let Some(enabled) = updates.enabled {
            self.enabled.set(enabled);
        }
        if let Some(server) = self.server.upgrade() {
            send_tool_list_changed(&server);
        }
    }
    /// Its entry in `tools/list`, in the order the SDK writes it.
    fn definition(&self, name: &str) -> Value {
        let tool = self.state.borrow();
        let mut out = Map::new();
        let mut put = |key: &str, value: Option<Value>| out.extend(value.map(|v| (key.to_string(), v)));
        put("name", Some(name.into()));
        put("title", tool.title.clone().map(Value::from));
        put("description", tool.description.clone().map(Value::from));
        put("inputSchema", Some(tool_input_schema(tool.input_schema.as_ref())));
        put("annotations", tool.annotations.as_ref().map(json::to_value));
        put("execution", Some(json!({ "taskSupport": "forbidden" })));
        put("_meta", tool._meta.clone().map(Value::Object));
        let output = tool.output_schema.as_ref().and_then(normalize_object_schema);
        put("outputSchema", output.map(|s| to_json_schema_compat(s, PipeStrategy::Output)));
        Value::Object(out)
    }
}
