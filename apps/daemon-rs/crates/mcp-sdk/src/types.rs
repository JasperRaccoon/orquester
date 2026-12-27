//! Port of `@modelcontextprotocol/sdk/types.js`: the protocol's schemas and the types they stand for.
//!
//! Every schema the SDK exports is here under its name, with `parse`, `safe_parse` and `accepts`. Those the daemon handles by
//! type (`CallToolRequestSchema`, …) know theirs; the others give the `Value`.
use crate::zod4::Schema;
use rt::ErrorClass;
use rt::json::{self, Map, Value};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::borrow::Cow;
use std::fmt;
use std::ops::Deref;

pub const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";
pub const DEFAULT_NEGOTIATED_PROTOCOL_VERSION: &str = "2025-03-26";
pub const SUPPORTED_PROTOCOL_VERSIONS: [&str; 5] = [LATEST_PROTOCOL_VERSION, "2025-06-18", "2025-03-26", "2024-11-05", "2024-10-07"];
/// The key of `_meta` that ties a message to a task.
pub const RELATED_TASK_META_KEY: &str = "io.modelcontextprotocol/related-task";
pub const JSONRPC_VERSION: &str = "2.0";

/// A schema and what it reads: an entry of this module, or any [`Schema`] for the bare `Value`.
pub trait SchemaOf: Copy + 'static {
    type Type: Clone + DeserializeOwned + 'static;
    fn schema(self) -> Schema;
}
impl SchemaOf for Schema {
    type Type = Value;
    fn schema(self) -> Schema {
        self
    }
}
macro_rules! schemas {
    ($($name:ident)*) => {
        $(#[allow(non_upper_case_globals)] pub const $name: Schema = Schema(stringify!($name));)*
        #[cfg(test)]
        pub(crate) const UNTYPED: &[Schema] = &[$($name),*];
    };
}
macro_rules! typed_schemas {
    ($($name:ident => $type:ty,)*) => {
        $(
            #[derive(Clone, Copy, Debug)]
            pub struct $name;
            impl SchemaOf for $name {
                type Type = $type;
                fn schema(self) -> Schema {
                    *self
                }
            }
            impl Deref for $name {
                type Target = Schema;
                fn deref(&self) -> &Schema {
                    &Schema(stringify!($name))
                }
            }
        )*
        #[cfg(test)]
        pub(crate) const TYPED: &[Schema] = &[$(Schema(stringify!($name))),*];
    };
}
typed_schemas! {
    InitializeRequestSchema => InitializeRequest,
    PingRequestSchema => PingRequest,
    ListToolsRequestSchema => ListToolsRequest,
    CallToolRequestSchema => CallToolRequest,
    SetLevelRequestSchema => SetLevelRequest,
    CancelledNotificationSchema => CancelledNotification,
    ProgressNotificationSchema => ProgressNotification,
    InitializedNotificationSchema => InitializedNotification,
    ToolListChangedNotificationSchema => ToolListChangedNotification,
    PromptListChangedNotificationSchema => PromptListChangedNotification,
    ResourceListChangedNotificationSchema => ResourceListChangedNotification,
    LoggingMessageNotificationSchema => LoggingMessageNotification,
    InitializeResultSchema => InitializeResult,
    EmptyResultSchema => EmptyResult,
    ListToolsResultSchema => ListToolsResult,
    CallToolResultSchema => CallToolResult,
    ToolSchema => Tool,
    ImplementationSchema => Implementation,
    ContentBlockSchema => ContentBlock,
}
schemas! {
    AnnotationsSchema AudioContentSchema BaseMetadataSchema BlobResourceContentsSchema BooleanSchemaSchema
    CallToolRequestParamsSchema CancelTaskRequestSchema CancelTaskResultSchema CancelledNotificationParamsSchema
    ClientCapabilitiesSchema ClientNotificationSchema ClientRequestSchema ClientResultSchema ClientTasksCapabilitySchema
    CompatibilityCallToolResultSchema CompleteRequestParamsSchema CompleteRequestSchema CompleteResultSchema
    CreateMessageRequestParamsSchema CreateMessageRequestSchema CreateMessageResultSchema
    CreateMessageResultWithToolsSchema CreateTaskResultSchema CursorSchema ElicitRequestFormParamsSchema
    ElicitRequestParamsSchema ElicitRequestSchema ElicitRequestURLParamsSchema ElicitResultSchema
    ElicitationCompleteNotificationParamsSchema ElicitationCompleteNotificationSchema EmbeddedResourceSchema
    EnumSchemaSchema GetPromptRequestParamsSchema GetPromptRequestSchema GetPromptResultSchema GetTaskPayloadRequestSchema
    GetTaskPayloadResultSchema GetTaskRequestSchema GetTaskResultSchema IconSchema IconsSchema ImageContentSchema
    InitializeRequestParamsSchema JSONRPCErrorResponseSchema JSONRPCErrorSchema JSONRPCMessageSchema
    JSONRPCNotificationSchema JSONRPCRequestSchema JSONRPCResponseSchema JSONRPCResultResponseSchema
    LegacyTitledEnumSchemaSchema ListChangedOptionsBaseSchema ListPromptsRequestSchema ListPromptsResultSchema
    ListResourceTemplatesRequestSchema ListResourceTemplatesResultSchema ListResourcesRequestSchema
    ListResourcesResultSchema ListRootsRequestSchema ListRootsResultSchema ListTasksRequestSchema ListTasksResultSchema
    LoggingLevelSchema LoggingMessageNotificationParamsSchema ModelHintSchema ModelPreferencesSchema
    MultiSelectEnumSchemaSchema NotificationSchema NumberSchemaSchema PaginatedRequestParamsSchema PaginatedRequestSchema
    PaginatedResultSchema PrimitiveSchemaDefinitionSchema ProgressNotificationParamsSchema ProgressSchema
    ProgressTokenSchema PromptArgumentSchema PromptMessageSchema PromptReferenceSchema PromptSchema
    ReadResourceRequestParamsSchema ReadResourceRequestSchema ReadResourceResultSchema RelatedTaskMetadataSchema
    RequestIdSchema RequestSchema ResourceContentsSchema ResourceLinkSchema ResourceReferenceSchema
    ResourceRequestParamsSchema ResourceSchema ResourceTemplateReferenceSchema ResourceTemplateSchema
    ResourceUpdatedNotificationParamsSchema ResourceUpdatedNotificationSchema ResultSchema RoleSchema RootSchema
    RootsListChangedNotificationSchema SamplingContentSchema SamplingMessageContentBlockSchema SamplingMessageSchema
    ServerCapabilitiesSchema ServerNotificationSchema ServerRequestSchema ServerResultSchema ServerTasksCapabilitySchema
    SetLevelRequestParamsSchema SingleSelectEnumSchemaSchema StringSchemaSchema SubscribeRequestParamsSchema
    SubscribeRequestSchema TaskAugmentedRequestParamsSchema TaskCreationParamsSchema TaskMetadataSchema TaskSchema
    TaskStatusNotificationParamsSchema TaskStatusNotificationSchema TaskStatusSchema TextContentSchema
    TextResourceContentsSchema TitledMultiSelectEnumSchemaSchema TitledSingleSelectEnumSchemaSchema ToolAnnotationsSchema
    ToolChoiceSchema ToolExecutionSchema ToolResultContentSchema ToolUseContentSchema UnsubscribeRequestParamsSchema
    UnsubscribeRequestSchema UntitledMultiSelectEnumSchemaSchema UntitledSingleSelectEnumSchemaSchema
}

/// Any message as it is on the wire, or a batch of them. Looked at with the `is_…` functions and [`rt::json`].
pub type JSONRPCMessage = Value;
/// `_meta`.
pub type Meta = Map<String, Value>;

pub fn is_jsonrpc_request(value: &Value) -> bool {
    JSONRPCRequestSchema.accepts(value)
}
pub fn is_jsonrpc_notification(value: &Value) -> bool {
    JSONRPCNotificationSchema.accepts(value)
}
pub fn is_jsonrpc_result_response(value: &Value) -> bool {
    JSONRPCResultResponseSchema.accepts(value)
}
pub fn is_jsonrpc_error_response(value: &Value) -> bool {
    JSONRPCErrorResponseSchema.accepts(value)
}
pub fn is_initialize_request(value: &Value) -> bool {
    InitializeRequestSchema.accepts(value)
}
pub fn is_initialized_notification(value: &Value) -> bool {
    InitializedNotificationSchema.accepts(value)
}
pub fn is_task_augmented_request_params(value: &Value) -> bool {
    TaskAugmentedRequestParamsSchema.accepts(value)
}

/// A message's `id`: a string or a whole number.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestId {
    Number(i64),
    String(String),
}
impl RequestId {
    /// The `id` a message has, if it is one.
    pub fn of(message: &Value) -> Option<Self> {
        json::from_ref(message.get("id")?).ok()
    }
    /// `Number(id)`, when that is a whole number.
    pub fn as_number(&self) -> Option<i64> {
        match self {
            Self::Number(n) => Some(*n),
            Self::String(s) => rt::num::safe_int(rt::num::number(s)),
        }
    }
}
impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number(n) => n.fmt(f),
            Self::String(s) => f.write_str(s),
        }
    }
}
impl From<i64> for RequestId {
    fn from(n: i64) -> Self {
        Self::Number(n)
    }
}
impl From<&str> for RequestId {
    fn from(s: &str) -> Self {
        Self::String(s.into())
    }
}
impl From<RequestId> for Value {
    fn from(id: RequestId) -> Self {
        match id {
            RequestId::Number(n) => n.into(),
            RequestId::String(s) => s.into(),
        }
    }
}

/// The numbers a JSON-RPC error carries: `ErrorCode::InvalidParams`.
pub struct ErrorCode;
#[allow(non_upper_case_globals)]
impl ErrorCode {
    pub const ConnectionClosed: i64 = -32000;
    pub const RequestTimeout: i64 = -32001;
    pub const ParseError: i64 = -32700;
    pub const InvalidRequest: i64 = -32600;
    pub const MethodNotFound: i64 = -32601;
    pub const InvalidParams: i64 = -32602;
    pub const InternalError: i64 = -32603;
    pub const UrlElicitationRequired: i64 = -32042;
}

/// `McpError`: an error with the code and data JSON-RPC has for it. `Err(McpError::new(…).into())` throws it; caught, its
/// fields are those of `error.downcast_ref::<McpError>()`, and `error.prop("code")` is the number.
#[derive(Clone, Debug, PartialEq)]
pub struct McpError {
    pub code: i64,
    /// `error.message`: `MCP error <code>: <message>`.
    pub message: String,
    pub data: Option<Value>,
}
impl McpError {
    /// `new McpError(code, message)`.
    pub fn new(code: i64, message: impl fmt::Display) -> Self {
        Self { code, message: format!("MCP error {code}: {message}"), data: None }
    }
    /// `new McpError(code, message, data)`.
    pub fn with_data(self, data: impl Into<Option<Value>>) -> Self {
        Self { data: data.into(), ..self }
    }
    /// `new UrlElicitationRequiredError(elicitations, message)`.
    pub fn url_elicitation_required(elicitations: Vec<Value>, message: Option<&str>) -> Self {
        let plural = format!("URL elicitation{} required", if elicitations.len() > 1 { "s" } else { "" });
        Self::new(ErrorCode::UrlElicitationRequired, message.unwrap_or(&plural)).with_data(json!({ "elicitations": elicitations }))
    }
    /// `error.elicitations` of a `UrlElicitationRequiredError`; empty for any other.
    pub fn elicitations(&self) -> &[Value] {
        self.data.as_ref().and_then(|d| json::get_array(d, &["elicitations"])).map_or(&[], Vec::as_slice)
    }
    /// The error a response's `error` object stands for.
    pub(crate) fn of_response(response: &Value) -> Self {
        let error = &response["error"];
        Self::new(error["code"].as_i64().unwrap_or_default(), error["message"].as_str().unwrap_or_default()).with_data(error.get("data").cloned())
    }
}
impl ErrorClass for McpError {
    fn name(&self) -> Cow<'static, str> {
        "McpError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> Map<String, Value> {
        let mut props = Map::from_iter([("code".to_string(), self.code.into())]);
        props.extend(self.data.clone().map(|d| ("data".into(), d)));
        props
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["code", "data", "name"]
    }
}

/// A request to send: `{ method, params }`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}
impl Request {
    /// `{ method, params }`; `params` may be `None`.
    pub fn new(method: impl Into<String>, params: impl Into<Option<Value>>) -> Self {
        Self { method: method.into(), params: params.into() }
    }
}
/// A notification to send: `{ method, params }`.
pub type Notification = Request;

macro_rules! message {
    ($(#[$doc:meta] $name:ident($params:ty);)*) => {
        $(
            #[$doc]
            #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
            pub struct $name {
                pub method: String,
                pub params: $params,
            }
        )*
    };
    (optional $(#[$doc:meta] $name:ident($params:ty);)*) => {
        $(
            #[$doc]
            #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
            pub struct $name {
                pub method: String,
                #[serde(default, skip_serializing_if = "Option::is_none")]
                pub params: Option<$params>,
            }
        )*
    };
}
message! {
    /// `initialize`.
    InitializeRequest(InitializeRequestParams);
    /// `tools/call`.
    CallToolRequest(CallToolRequestParams);
    /// `logging/setLevel`.
    SetLevelRequest(SetLevelRequestParams);
    /// `notifications/cancelled`.
    CancelledNotification(CancelledNotificationParams);
    /// `notifications/progress`.
    ProgressNotification(ProgressNotificationParams);
    /// `notifications/message`.
    LoggingMessageNotification(LoggingMessageNotificationParams);
}
message! { optional
    /// `ping`.
    PingRequest(MetaParams);
    /// `tools/list`.
    ListToolsRequest(PaginatedRequestParams);
    /// `notifications/initialized`.
    InitializedNotification(MetaParams);
    /// `notifications/tools/list_changed`.
    ToolListChangedNotification(MetaParams);
    /// `notifications/prompts/list_changed`.
    PromptListChangedNotification(MetaParams);
    /// `notifications/resources/list_changed`.
    ResourceListChangedNotification(MetaParams);
}

macro_rules! object {
    ($(#[$doc:meta])* $name:ident { $($(#[$fdoc:meta])* $field:ident: $type:ty,)* }) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct $name { $($(#[$fdoc])* pub $field: $type,)* }
    };
}
object! {
    /// Params with nothing but `_meta`.
    #[derive(Default)]
    MetaParams {
        #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
        _meta: Option<Meta>,
    }
}
object! {
    #[derive(Default)]
    PaginatedRequestParams {
        #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
        _meta: Option<Meta>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<String>,
    }
}
object! {
    InitializeRequestParams {
        #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
        _meta: Option<Meta>,
        protocol_version: String,
        capabilities: ClientCapabilities,
        client_info: Implementation,
    }
}
object! {
    /// What `tools/call` asks, and what `client.call_tool` takes.
    #[derive(Default)]
    CallToolRequestParams {
        #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
        _meta: Option<Meta>,
        /// `{ ttl }` when it is to run as a task.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<Value>,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        arguments: Option<Map<String, Value>>,
    }
}
object! {
    SetLevelRequestParams {
        #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
        _meta: Option<Meta>,
        level: LoggingLevel,
    }
}
object! {
    CancelledNotificationParams {
        #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
        _meta: Option<Meta>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<RequestId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    }
}
object! {
    ProgressNotificationParams {
        #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
        _meta: Option<Meta>,
        progress: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        progress_token: RequestId,
    }
}
object! {
    LoggingMessageNotificationParams {
        #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
        _meta: Option<Meta>,
        level: LoggingLevel,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        logger: Option<String>,
        #[serde(default)]
        data: Value,
    }
}
object! {
    /// How far a request is, as `onprogress` is told.
    Progress {
        progress: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    }
}

/// Ordered by severity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LoggingLevel {
    Debug,
    Info,
    Notice,
    Warning,
    Error,
    Critical,
    Alert,
    Emergency,
}

/// `{ tools: { listChanged: true }, … }`, as JSON.
pub type ServerCapabilities = Value;
/// `{ roots: { listChanged: true }, … }`, as JSON.
pub type ClientCapabilities = Value;

object! {
    /// Who a client or a server is: `{ name, version }` and what it may show.
    #[derive(Default)]
    Implementation {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icons: Option<Vec<Value>>,
        version: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        website_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
    }
}
impl Implementation {
    /// `{ name, version }`.
    pub fn new(name: impl Into<String>, version: impl Into<String>) -> Self {
        Self { name: name.into(), version: version.into(), ..Self::default() }
    }
}
object! {
    InitializeResult {
        #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
        _meta: Option<Meta>,
        protocol_version: String,
        capabilities: ServerCapabilities,
        server_info: Implementation,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instructions: Option<String>,
        /// Whatever else the server put there.
        #[serde(flatten)]
        extra: Map<String, Value>,
    }
}
/// `{}`, or `_meta` alone.
pub type EmptyResult = MetaParams;

object! {
    #[derive(Default)]
    ToolAnnotations {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        read_only_hint: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        destructive_hint: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idempotent_hint: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        open_world_hint: Option<bool>,
    }
}
object! {
    /// `{ taskSupport: "required" | "optional" | "forbidden" }`.
    #[derive(Default)]
    ToolExecution {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_support: Option<String>,
    }
}
object! {
    /// An entry of `tools/list`, in the schema's key order.
    #[derive(Default)]
    Tool {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icons: Option<Vec<Value>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        /// JSON Schema.
        input_schema: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_schema: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        annotations: Option<ToolAnnotations>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        execution: Option<ToolExecution>,
        #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
        _meta: Option<Meta>,
    }
}
object! {
    #[derive(Default)]
    ListToolsResult {
        #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
        _meta: Option<Meta>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next_cursor: Option<String>,
        tools: Vec<Tool>,
        /// Whatever else the server put there.
        #[serde(flatten)]
        extra: Map<String, Value>,
    }
}
object! {
    /// What a tool answers.
    #[derive(Default)]
    CallToolResult {
        #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
        _meta: Option<Meta>,
        #[serde(default)]
        content: Vec<ContentBlock>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        structured_content: Option<Map<String, Value>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        is_error: Option<bool>,
        /// Whatever else the tool put there.
        #[serde(flatten)]
        extra: Map<String, Value>,
    }
}
impl CallToolResult {
    /// `{ content: [{ type: "text", text }] }`.
    pub fn text(text: impl Into<String>) -> Self {
        Self { content: vec![ContentBlock::text(text)], ..Self::default() }
    }
    /// `{ content: [{ type: "text", text }], isError: true }`.
    pub fn error(text: impl Into<String>) -> Self {
        Self { is_error: Some(true), ..Self::text(text) }
    }
}

/// A piece of what a tool answers.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text(TextContent),
    Image(ImageContent),
    Audio(ImageContent),
    ResourceLink(ResourceLink),
    Resource(EmbeddedResource),
}
/// The schemas put `type` first, but for a link's, which comes last.
impl Serialize for ContentBlock {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct First<'a, T> {
            r#type: &'static str,
            #[serde(flatten)]
            rest: &'a T,
        }
        #[derive(Serialize)]
        struct Last<'a> {
            #[serde(flatten)]
            rest: &'a ResourceLink,
            r#type: &'static str,
        }
        match self {
            Self::Text(rest) => First { r#type: "text", rest }.serialize(serializer),
            Self::Image(rest) => First { r#type: "image", rest }.serialize(serializer),
            Self::Audio(rest) => First { r#type: "audio", rest }.serialize(serializer),
            Self::ResourceLink(rest) => Last { rest, r#type: "resource_link" }.serialize(serializer),
            Self::Resource(rest) => First { r#type: "resource", rest }.serialize(serializer),
        }
    }
}
impl ContentBlock {
    /// `{ type: "text", text }`.
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text(TextContent { text: text.into(), ..TextContent::default() })
    }
    /// `{ type: "image", data, mimeType }`; `data` in base64.
    pub fn image(data: impl Into<String>, mime_type: impl Into<String>) -> Self {
        Self::Image(ImageContent { data: data.into(), mime_type: mime_type.into(), ..ImageContent::default() })
    }
    /// The text of a text block.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(t) => Some(&t.text),
            _ => None,
        }
    }
}
object! {
    #[derive(Default)]
    TextContent {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        annotations: Option<Value>,
        #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
        _meta: Option<Meta>,
    }
}
object! {
    /// An image, or a sound: `data` in base64.
    #[derive(Default)]
    ImageContent {
        data: String,
        mime_type: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        annotations: Option<Value>,
        #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
        _meta: Option<Meta>,
    }
}
object! {
    #[derive(Default)]
    ResourceLink {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icons: Option<Vec<Value>>,
        uri: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mime_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        annotations: Option<Value>,
        #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
        _meta: Option<Meta>,
    }
}
object! {
    EmbeddedResource {
        /// `{ uri, mimeType?, text }` or `{ uri, mimeType?, blob }`.
        resource: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        annotations: Option<Value>,
        #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
        _meta: Option<Meta>,
    }
}
