//! Port of apps/daemon/src/agent-host/adapters/grok/acp/_generated/schema.ts
//!
//! Written by `generate.mjs` at the crate's root; do not edit by hand.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use indexmap::IndexMap;

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentAuthCapabilities {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Whether the agent supports the logout method.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub logout: Option<Option<LogoutCapabilities>>,
}

/// Capabilities supported by the agent.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentCapabilities {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub auth: Option<AgentAuthCapabilities>,
    /// Whether the agent supports `session/load`.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub load_session: Option<bool>,
    /// MCP capabilities supported by the agent.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub mcp_capabilities: Option<McpCapabilities>,
    /// Prompt capabilities supported by the agent.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub prompt_capabilities: Option<PromptCapabilities>,
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub session_capabilities: Option<SessionCapabilities>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentNotification {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub method: String,
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentRequest {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub id: RequestId,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub method: String,
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

/// `AgentResponse` with `error`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentResponseError {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub error: AcpError,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub id: RequestId,
}

/// `AgentResponse` without `error`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentResponseResult {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub id: RequestId,
    /// All possible responses that an agent can send to a client.
    pub result: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum AgentResponse {
    /// With `error`.
    Error(AgentResponseError),
    Result(AgentResponseResult),
}
impl Default for AgentResponse {
    fn default() -> Self {
        Self::Result(Default::default())
    }
}
impl<'de> Deserialize<'de> for AgentResponse {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(d)?;
        if value.get("error").is_some() { serde_json::from_value(value).map(Self::Error) } else { serde_json::from_value(value).map(Self::Result) }.map_err(serde::de::Error::custom)
    }
}

/// Optional annotations for the client.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Annotations {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub audience: Option<Option<Vec<Role>>>,
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<Option<String>>,
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub priority: Option<Option<f64>>,
}

/// Audio provided to or from an LLM.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AudioContent {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Option<Annotations>>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub data: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub mime_type: String,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AuthCapabilities {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Whether the client supports `terminal` authentication methods.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub terminal: Option<bool>,
}

/// Request parameters for the authenticate method.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AuthenticateRequest {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The ID of the authentication method to use.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub method_id: String,
}

/// Response to the `authenticate` method.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AuthenticateResponse {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AuthEnvVar {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Human-readable label for this variable, displayed in client UI.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub label: Option<Option<String>>,
    /// The environment variable name (e.g.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
    /// Whether this variable is optional.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub optional: Option<bool>,
    /// Whether this value is a secret (e.g.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub secret: Option<bool>,
}

/// Describes an available authentication method.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum AuthMethod {
    #[serde(rename = "env_var")]
    EnvVar(AuthMethodEnvVar),
    #[serde(rename = "terminal")]
    Terminal(AuthMethodTerminal),
    /// One without a `type`, or with one this build does not know.
    #[serde(untagged)]
    Agent(AuthMethodAgent),
}
impl AuthMethod {
    /// Its `type`, `""` without one.
    pub fn type_name(&self) -> &str {
        match self {
            Self::EnvVar(_) => "env_var",
            Self::Terminal(_) => "terminal",
            Self::Agent(_) => "",
        }
    }
}
impl Default for AuthMethod {
    fn default() -> Self {
        Self::Agent(Default::default())
    }
}

/// Agent handles authentication itself.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AuthMethodAgent {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Optional description providing more details about this authentication method.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub description: Option<Option<String>>,
    /// Unique identifier for this authentication method.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub id: String,
    /// Human-readable name of the authentication method.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AuthMethodEnvVar {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Optional description providing more details about this authentication method.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub description: Option<Option<String>>,
    /// Unique identifier for this authentication method.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub id: String,
    /// Optional link to a page where the user can obtain their credentials.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub link: Option<Option<String>>,
    /// Human-readable name of the authentication method.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
    /// The environment variables the client should set.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub vars: Vec<AuthEnvVar>,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AuthMethodTerminal {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Additional arguments to pass when running the agent binary for terminal auth.
    #[serde(deserialize_with = "super::optional_vec", skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    /// Optional description providing more details about this authentication method.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub description: Option<Option<String>>,
    /// Additional environment variables to set when running the agent binary for terminal auth.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub env: Option<IndexMap<String, String>>,
    /// Unique identifier for this authentication method.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub id: String,
    /// Human-readable name of the authentication method.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
}

/// Information about a command.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AvailableCommand {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Human-readable description of what the command does.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub description: String,
    /// Input for the command if required
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub input: Option<Option<AvailableCommandInput>>,
    /// Command name (e.g., `create_plan`, `research_codebase`).
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
}

/// The input specification for a command.
pub type AvailableCommandInput = UnstructuredCommandInput;

/// Available commands are ready or have changed
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AvailableCommandsUpdate {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Commands the agent can execute
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub available_commands: Vec<AvailableCommand>,
}

/// Binary resource contents.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BlobResourceContents {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub blob: String,
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<Option<String>>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub uri: String,
}

/// Schema for boolean properties in an elicitation form.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BooleanPropertySchema {
    /// Default value.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub default: Option<Option<bool>>,
    /// Human-readable description.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub description: Option<Option<String>>,
    /// Optional title for the property.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub title: Option<Option<String>>,
}

/// Notification to cancel ongoing operations for a session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CancelNotification {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The ID of the session to cancel operations for.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CancelRequestNotification {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The ID of the request to cancel.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub request_id: RequestId,
}

/// Capabilities supported by the client.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientCapabilities {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub auth: Option<AuthCapabilities>,
    /// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub elicitation: Option<Option<ElicitationCapabilities>>,
    /// File system capabilities supported by the client.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub fs: Option<FileSystemCapabilities>,
    /// Whether the Client support all `terminal/*` methods.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub terminal: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientNotification {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub method: String,
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientRequest {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub id: RequestId,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub method: String,
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

/// `ClientResponse` with `error`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientResponseError {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub error: AcpError,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub id: RequestId,
}

/// `ClientResponse` without `error`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientResponseResult {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub id: RequestId,
    /// All possible responses that a client can send to an agent.
    pub result: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum ClientResponse {
    /// With `error`.
    Error(ClientResponseError),
    Result(ClientResponseResult),
}
impl Default for ClientResponse {
    fn default() -> Self {
        Self::Result(Default::default())
    }
}
impl<'de> Deserialize<'de> for ClientResponse {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(d)?;
        if value.get("error").is_some() { serde_json::from_value(value).map(Self::Error) } else { serde_json::from_value(value).map(Self::Result) }.map_err(serde::de::Error::custom)
    }
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CloseSessionRequest {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The ID of the session to close.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CloseSessionResponse {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

/// Session configuration options have been updated.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConfigOptionUpdate {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The full set of configuration options and their current values.
    pub config_options: Value,
}

/// Standard content block (text, images, resources).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Content {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The actual content block.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub content: ContentBlock,
}

/// Content blocks represent displayable information in the Agent Client Protocol.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ContentBlock {
    #[serde(rename = "text")]
    Text(TextContent),
    #[serde(rename = "image")]
    Image(ImageContent),
    #[serde(rename = "audio")]
    Audio(AudioContent),
    #[serde(rename = "resource_link")]
    ResourceLink(ResourceLink),
    #[serde(rename = "resource")]
    Resource(EmbeddedResource),
    /// A `type` this build does not know: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl ContentBlock {
    /// Its `type`, `""` without one.
    pub fn type_name(&self) -> &str {
        match self {
            Self::Text(_) => "text",
            Self::Image(_) => "image",
            Self::Audio(_) => "audio",
            Self::ResourceLink(_) => "resource_link",
            Self::Resource(_) => "resource",
            Self::Unrecognized(value) => value.get("type").and_then(Value::as_str).unwrap_or(""),
        }
    }
}
impl Default for ContentBlock {
    fn default() -> Self {
        Self::Unrecognized(Value::Null)
    }
}

/// A streamed item of content
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ContentChunk {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// A single item of content
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub content: ContentBlock,
    /// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub message_id: Option<Option<String>>,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Cost {
    /// Total cumulative cost for session.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub amount: f64,
    /// ISO 4217 currency code (e.g., "USD", "EUR").
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub currency: String,
}

/// Request to create a new terminal and execute a command.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CreateTerminalRequest {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Array of command arguments.
    #[serde(deserialize_with = "super::optional_vec", skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    /// The command to execute.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub command: String,
    /// Working directory for the command (absolute path).
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub cwd: Option<Option<String>>,
    /// Environment variables for the command.
    #[serde(deserialize_with = "super::optional_vec", skip_serializing_if = "Option::is_none")]
    pub env: Option<Vec<EnvVariable>>,
    /// Maximum number of output bytes to retain.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub output_byte_limit: Option<Option<i64>>,
    /// The session ID for this request.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
}

/// Response containing the ID of the created terminal.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CreateTerminalResponse {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The unique identifier for the created terminal.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub terminal_id: String,
}

/// The current mode of the session has changed See protocol docs: [Session Modes](https://agentclientprotocol.com/protocol/session-modes)
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CurrentModeUpdate {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The ID of the current mode
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub current_mode_id: SessionModeId,
}

/// A diff representing file modifications.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Diff {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The new content after modification.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub new_text: String,
    /// The original content (None for new files).
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub old_text: Option<Option<String>>,
    /// The file path being modified.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub path: String,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ElicitationAcceptAction {
    /// The user-provided content, if any, as an object matching the requested schema.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub content: Option<Option<IndexMap<String, ElicitationContentValue>>>,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action")]
pub enum ElicitationAction {
    #[serde(rename = "accept")]
    Accept(ElicitationAcceptAction),
    #[serde(rename = "decline")]
    Decline,
    #[serde(rename = "cancel")]
    Cancel,
    /// A `action` this build does not know: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl ElicitationAction {
    /// Its `action`, `""` without one.
    pub fn action(&self) -> &str {
        match self {
            Self::Accept(_) => "accept",
            Self::Decline => "decline",
            Self::Cancel => "cancel",
            Self::Unrecognized(value) => value.get("action").and_then(Value::as_str).unwrap_or(""),
        }
    }
}
impl Default for ElicitationAction {
    fn default() -> Self {
        Self::Unrecognized(Value::Null)
    }
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ElicitationCapabilities {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Whether the client supports form-based elicitation.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub form: Option<Option<ElicitationFormCapabilities>>,
    /// Whether the client supports URL-based elicitation.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub url: Option<Option<ElicitationUrlCapabilities>>,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ElicitationCompleteNotification {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The ID of the elicitation that completed.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub elicitation_id: ElicitationId,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ElicitationContentValue {
    String(String),
    Number(serde_json::Number),
    Boolean(bool),
    Strings(Vec<String>),
}
impl Default for ElicitationContentValue {
    fn default() -> Self {
        Self::String(String::new())
    }
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ElicitationFormCapabilities {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ElicitationFormMode {
    /// A JSON Schema describing the form fields to present to the user.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub requested_schema: ElicitationSchema,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
pub type ElicitationId = String;

/// Property schema for elicitation form fields.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ElicitationPropertySchema {
    #[serde(rename = "string")]
    String(StringPropertySchema),
    #[serde(rename = "number")]
    Number(NumberPropertySchema),
    #[serde(rename = "integer")]
    Integer(IntegerPropertySchema),
    #[serde(rename = "boolean")]
    Boolean(BooleanPropertySchema),
    #[serde(rename = "array")]
    Array(MultiSelectPropertySchema),
    /// A `type` this build does not know: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl ElicitationPropertySchema {
    /// Its `type`, `""` without one.
    pub fn type_name(&self) -> &str {
        match self {
            Self::String(_) => "string",
            Self::Number(_) => "number",
            Self::Integer(_) => "integer",
            Self::Boolean(_) => "boolean",
            Self::Array(_) => "array",
            Self::Unrecognized(value) => value.get("type").and_then(Value::as_str).unwrap_or(""),
        }
    }
}
impl Default for ElicitationPropertySchema {
    fn default() -> Self {
        Self::Unrecognized(Value::Null)
    }
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode")]
pub enum ElicitationRequest {
    #[serde(rename = "form")]
    Form(ElicitationFormMode),
    #[serde(rename = "url")]
    Url(ElicitationUrlMode),
    /// A `mode` this build does not know: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl ElicitationRequest {
    /// Its `mode`, `""` without one.
    pub fn mode(&self) -> &str {
        match self {
            Self::Form(_) => "form",
            Self::Url(_) => "url",
            Self::Unrecognized(value) => value.get("mode").and_then(Value::as_str).unwrap_or(""),
        }
    }
}
impl Default for ElicitationRequest {
    fn default() -> Self {
        Self::Unrecognized(Value::Null)
    }
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ElicitationResponse {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The user's action in response to the elicitation.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub action: ElicitationAction,
}

/// Type-safe elicitation schema for requesting structured user input.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ElicitationSchema {
    /// Optional description of what this schema represents.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub description: Option<Option<String>>,
    /// Property definitions (must be primitive types).
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub properties: Option<IndexMap<String, ElicitationPropertySchema>>,
    /// List of required property names.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub required: Option<Option<Vec<String>>>,
    /// Optional title for the schema.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub title: Option<Option<String>>,
    /// Type discriminator.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub r#type: Option<ElicitationSchemaType>,
}

rt::string_enum! {
    /// Type discriminator for elicitation schemas.
    pub enum ElicitationSchemaType {
        Object = "object",
        ..Other
    }
}
impl Default for ElicitationSchemaType {
    fn default() -> Self {
        Self::Object
    }
}

rt::string_enum! {
    /// Items definition for untitled multi-select enum properties.
    pub enum ElicitationStringType {
        String = "string",
        ..Other
    }
}
impl Default for ElicitationStringType {
    fn default() -> Self {
        Self::String
    }
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ElicitationUrlCapabilities {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ElicitationUrlMode {
    /// The unique identifier for this elicitation.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub elicitation_id: ElicitationId,
    /// The URL to direct the user to.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub url: String,
}

/// The contents of a resource, embedded into a prompt or tool call result.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EmbeddedResource {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Option<Annotations>>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub resource: EmbeddedResourceResource,
}

/// Resource content that can be embedded in a message.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum EmbeddedResourceResource {
    /// With `blob`.
    Blob(BlobResourceContents),
    Text(TextResourceContents),
}
impl Default for EmbeddedResourceResource {
    fn default() -> Self {
        Self::Text(Default::default())
    }
}
impl<'de> Deserialize<'de> for EmbeddedResourceResource {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(d)?;
        if value.get("blob").is_some() { serde_json::from_value(value).map(Self::Blob) } else { serde_json::from_value(value).map(Self::Text) }.map_err(serde::de::Error::custom)
    }
}

/// A titled enum option with a const value and human-readable title.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnumOption {
    /// The constant value for this option.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub r#const: String,
    /// Human-readable title for this option.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub title: String,
}

/// An environment variable to set when launching an MCP server.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnvVariable {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The name of the environment variable.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
    /// The value to set for the environment variable.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub value: String,
}

/// JSON-RPC error object.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AcpError {
    /// A number indicating the error type that occurred.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub code: ErrorCode,
    /// Optional primitive or structured value that contains additional information about the error.
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    /// A string providing a short description of the error.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub message: String,
}

/// Predefined error codes for common JSON-RPC and ACP-specific errors.
pub type ErrorCode = i64;

/// Allows the Agent to send an arbitrary notification that is not part of the ACP spec.
pub type ExtNotification = Value;

/// Allows for sending an arbitrary request that is not part of the ACP spec.
pub type ExtRequest = Value;

/// Allows for sending an arbitrary response to an \[`ExtRequest`] that is not part of the ACP spec.
pub type ExtResponse = Value;

/// File system capabilities that a client may support.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FileSystemCapabilities {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Whether the Client supports `fs/read_text_file` requests.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub read_text_file: Option<bool>,
    /// Whether the Client supports `fs/write_text_file` requests.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub write_text_file: Option<bool>,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ForkSessionRequest {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The working directory for this session.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub cwd: String,
    /// List of MCP servers to connect to for this session.
    #[serde(deserialize_with = "super::optional_vec", skip_serializing_if = "Option::is_none")]
    pub mcp_servers: Option<Vec<McpServer>>,
    /// The ID of the session to fork.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ForkSessionResponse {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Initial session configuration options if supported by the Agent.
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub config_options: Option<Value>,
    /// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub models: Option<Option<SessionModelState>>,
    /// Initial mode state if supported by the Agent See protocol docs: [Session Modes](https://agentclientprotocol.com/protocol/session-modes)
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub modes: Option<Option<SessionModeState>>,
    /// Unique identifier for the newly created forked session.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
}

/// An HTTP header to set when making requests to the MCP server.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HttpHeader {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The name of the HTTP header.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
    /// The value to set for the HTTP header.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub value: String,
}

/// An image provided to or from an LLM.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ImageContent {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Option<Annotations>>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub data: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub mime_type: String,
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub uri: Option<Option<String>>,
}

/// Metadata about the implementation of the client or agent.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Implementation {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Intended for programmatic or logical use, but can be used as a display name fallback if title isn’t present.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
    /// Intended for UI and end-user contexts — optimized to be human-readable and easily understood.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub title: Option<Option<String>>,
    /// Version of the implementation.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub version: String,
}

/// Request parameters for the initialize method.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct InitializeRequest {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Capabilities supported by the client.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub client_capabilities: Option<ClientCapabilities>,
    /// Information about the Client name and version sent to the Agent.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub client_info: Option<Option<Implementation>>,
    /// The latest protocol version supported by the client.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub protocol_version: ProtocolVersion,
}

/// Response to the `initialize` method.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct InitializeResponse {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Capabilities supported by the agent.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub agent_capabilities: Option<AgentCapabilities>,
    /// Information about the Agent name and version sent to the Client.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub agent_info: Option<Option<Implementation>>,
    /// Authentication methods supported by the agent.
    #[serde(deserialize_with = "super::optional_vec", skip_serializing_if = "Option::is_none")]
    pub auth_methods: Option<Vec<AuthMethod>>,
    /// The protocol version the client specified if supported by the agent, or the latest protocol version supported by the agent.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub protocol_version: ProtocolVersion,
}

/// Schema for integer properties in an elicitation form.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IntegerPropertySchema {
    /// Default value.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub default: Option<Option<i64>>,
    /// Human-readable description.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub description: Option<Option<String>>,
    /// Maximum value (inclusive).
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub maximum: Option<Option<i64>>,
    /// Minimum value (inclusive).
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub minimum: Option<Option<i64>>,
    /// Optional title for the property.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub title: Option<Option<String>>,
}

/// Request to kill a terminal without releasing it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KillTerminalRequest {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The session ID for this request.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
    /// The ID of the terminal to kill.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub terminal_id: String,
}

/// Response to `terminal/kill` method
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KillTerminalResponse {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

/// Request parameters for listing existing sessions.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ListSessionsRequest {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Opaque cursor token from a previous response's nextCursor field for cursor-based pagination
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Option<String>>,
    /// Filter sessions by working directory.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub cwd: Option<Option<String>>,
}

/// Response from listing sessions.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ListSessionsResponse {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Opaque cursor token.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<Option<String>>,
    /// Array of session information objects
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub sessions: Vec<SessionInfo>,
}

/// Request parameters for loading an existing session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LoadSessionRequest {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The working directory for this session.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub cwd: String,
    /// List of MCP servers to connect to for this session.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub mcp_servers: Vec<McpServer>,
    /// The ID of the session to load.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
}

/// Response from loading an existing session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LoadSessionResponse {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Initial session configuration options if supported by the Agent.
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub config_options: Option<Value>,
    /// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub models: Option<Option<SessionModelState>>,
    /// Initial mode state if supported by the Agent See protocol docs: [Session Modes](https://agentclientprotocol.com/protocol/session-modes)
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub modes: Option<Option<SessionModeState>>,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LogoutCapabilities {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LogoutRequest {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LogoutResponse {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

/// MCP capabilities supported by the agent
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpCapabilities {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Agent supports \[`McpServer::Http`].
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub http: Option<bool>,
    /// Agent supports \[`McpServer::Sse`].
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub sse: Option<bool>,
}

/// Configuration for connecting to an MCP (Model Context Protocol) server.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum McpServer {
    #[serde(rename = "http")]
    Http(McpServerHttp),
    #[serde(rename = "sse")]
    Sse(McpServerSse),
    /// One without a `type`, or with one this build does not know.
    #[serde(untagged)]
    Stdio(McpServerStdio),
}
impl McpServer {
    /// Its `type`, `""` without one.
    pub fn type_name(&self) -> &str {
        match self {
            Self::Http(_) => "http",
            Self::Sse(_) => "sse",
            Self::Stdio(_) => "",
        }
    }
}
impl Default for McpServer {
    fn default() -> Self {
        Self::Stdio(Default::default())
    }
}

/// HTTP transport configuration for MCP.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpServerHttp {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// HTTP headers to set when making requests to the MCP server.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub headers: Vec<HttpHeader>,
    /// Human-readable name identifying this MCP server.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
    /// URL to the MCP server.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub url: String,
}

/// SSE transport configuration for MCP.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpServerSse {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// HTTP headers to set when making requests to the MCP server.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub headers: Vec<HttpHeader>,
    /// Human-readable name identifying this MCP server.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
    /// URL to the MCP server.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub url: String,
}

/// Stdio transport configuration for MCP.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpServerStdio {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Command-line arguments to pass to the MCP server.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub args: Vec<String>,
    /// Path to the MCP server executable.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub command: String,
    /// Environment variables to set when launching the MCP server.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub env: Vec<EnvVariable>,
    /// Human-readable name identifying this MCP server.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
pub type ModelId = String;

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelInfo {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Optional description of the model.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub description: Option<Option<String>>,
    /// Unique identifier for the model.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub model_id: ModelId,
    /// Human-readable name of the model.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
}

/// Items for a multi-select (array) property schema.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum MultiSelectItems {
    /// With `anyOf`.
    Titled(TitledMultiSelectItems),
    Untitled(UntitledMultiSelectItems),
}
impl Default for MultiSelectItems {
    fn default() -> Self {
        Self::Untitled(Default::default())
    }
}
impl<'de> Deserialize<'de> for MultiSelectItems {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(d)?;
        if value.get("anyOf").is_some() { serde_json::from_value(value).map(Self::Titled) } else { serde_json::from_value(value).map(Self::Untitled) }.map_err(serde::de::Error::custom)
    }
}

/// Schema for multi-select (array) properties in an elicitation form.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MultiSelectPropertySchema {
    /// Default selected values.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub default: Option<Option<Vec<String>>>,
    /// Human-readable description.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub description: Option<Option<String>>,
    /// The items definition describing allowed values.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub items: MultiSelectItems,
    /// Maximum number of items to select.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub max_items: Option<Option<i64>>,
    /// Minimum number of items to select.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub min_items: Option<Option<i64>>,
    /// Optional title for the property.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub title: Option<Option<String>>,
}

/// Request parameters for creating a new session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NewSessionRequest {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The working directory for this session.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub cwd: String,
    /// List of MCP (Model Context Protocol) servers the agent should connect to.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub mcp_servers: Vec<McpServer>,
}

/// Response from creating a new session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NewSessionResponse {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Initial session configuration options if supported by the Agent.
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub config_options: Option<Value>,
    /// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub models: Option<Option<SessionModelState>>,
    /// Initial mode state if supported by the Agent See protocol docs: [Session Modes](https://agentclientprotocol.com/protocol/session-modes)
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub modes: Option<Option<SessionModeState>>,
    /// Unique identifier for the created session.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
}

/// Schema for number (floating-point) properties in an elicitation form.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NumberPropertySchema {
    /// Default value.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub default: Option<Option<f64>>,
    /// Human-readable description.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub description: Option<Option<String>>,
    /// Maximum value (inclusive).
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub maximum: Option<Option<f64>>,
    /// Minimum value (inclusive).
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub minimum: Option<Option<f64>>,
    /// Optional title for the property.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub title: Option<Option<String>>,
}

/// An option presented to the user when requesting permission.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PermissionOption {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Hint about the nature of this permission option.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub kind: PermissionOptionKind,
    /// Human-readable label to display to the user.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
    /// Unique identifier for this permission option.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub option_id: PermissionOptionId,
}

/// Unique identifier for a permission option.
pub type PermissionOptionId = String;

rt::string_enum! {
    /// The type of permission option being presented to the user.
    pub enum PermissionOptionKind {
        AllowOnce = "allow_once",
        AllowAlways = "allow_always",
        RejectOnce = "reject_once",
        RejectAlways = "reject_always",
        ..Other
    }
}
impl Default for PermissionOptionKind {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

/// An execution plan for accomplishing complex tasks.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Plan {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The list of tasks to be accomplished.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub entries: Vec<PlanEntry>,
}

/// A single entry in the execution plan.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlanEntry {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Human-readable description of what this task aims to accomplish.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub content: String,
    /// The relative importance of this task.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub priority: PlanEntryPriority,
    /// Current execution status of this task.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub status: PlanEntryStatus,
}

rt::string_enum! {
    /// Priority levels for plan entries.
    pub enum PlanEntryPriority {
        High = "high",
        Medium = "medium",
        Low = "low",
        ..Other
    }
}
impl Default for PlanEntryPriority {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

rt::string_enum! {
    /// Status of a plan entry in the execution flow.
    pub enum PlanEntryStatus {
        Pending = "pending",
        InProgress = "in_progress",
        Completed = "completed",
        ..Other
    }
}
impl Default for PlanEntryStatus {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

/// Prompt capabilities supported by the agent in `session/prompt` requests.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PromptCapabilities {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Agent supports \[`ContentBlock::Audio`].
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub audio: Option<bool>,
    /// Agent supports embedded context in `session/prompt` requests.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub embedded_context: Option<bool>,
    /// Agent supports \[`ContentBlock::Image`].
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub image: Option<bool>,
}

/// Request parameters for sending a user prompt to the agent.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PromptRequest {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub message_id: Option<Option<String>>,
    /// The blocks of content that compose the user's message.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub prompt: Vec<ContentBlock>,
    /// The ID of the session to send this user message to
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
}

/// Response from processing a user prompt.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PromptResponse {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Indicates why the agent stopped processing the turn.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub stop_reason: StopReason,
    /// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub usage: Option<Option<Usage>>,
    /// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub user_message_id: Option<Option<String>>,
}

/// Protocol version identifier.
pub type ProtocolVersion = i64;

/// Request to read content from a text file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReadTextFileRequest {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Maximum number of lines to read.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub limit: Option<Option<i64>>,
    /// Line number to start reading from (1-based).
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub line: Option<Option<i64>>,
    /// Absolute path to the file to read.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub path: String,
    /// The session ID for this request.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
}

/// Response containing the contents of a text file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReadTextFileResponse {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub content: String,
}

/// Request to release a terminal and free its resources.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReleaseTerminalRequest {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The session ID for this request.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
    /// The ID of the terminal to release.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub terminal_id: String,
}

/// Response to terminal/release method
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReleaseTerminalResponse {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

/// JSON RPC Request Id An identifier established by the Client that MUST contain a String, Number, or NULL value if included.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestId {
    #[default]
    Null,
    Number(serde_json::Number),
    String(String),
}

/// The outcome of a permission request.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome")]
pub enum RequestPermissionOutcome {
    #[serde(rename = "cancelled")]
    Cancelled,
    #[serde(rename = "selected")]
    Selected(SelectedPermissionOutcome),
    /// A `outcome` this build does not know: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl RequestPermissionOutcome {
    /// Its `outcome`, `""` without one.
    pub fn outcome(&self) -> &str {
        match self {
            Self::Cancelled => "cancelled",
            Self::Selected(_) => "selected",
            Self::Unrecognized(value) => value.get("outcome").and_then(Value::as_str).unwrap_or(""),
        }
    }
}
impl Default for RequestPermissionOutcome {
    fn default() -> Self {
        Self::Unrecognized(Value::Null)
    }
}

/// Request for user permission to execute a tool call.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RequestPermissionRequest {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Available permission options for the user to choose from.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub options: Vec<PermissionOption>,
    /// The session ID for this request.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
    /// Details about the tool call requiring permission.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub tool_call: ToolCallUpdate,
}

/// Response to a permission request.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RequestPermissionResponse {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The user's decision on the permission request.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub outcome: RequestPermissionOutcome,
}

/// A resource that the server is capable of reading, included in a prompt or tool call result.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ResourceLink {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Option<Annotations>>,
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub description: Option<Option<String>>,
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<Option<String>>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub size: Option<Option<i64>>,
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub title: Option<Option<String>>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub uri: String,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ResumeSessionRequest {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The working directory for this session.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub cwd: String,
    /// List of MCP servers to connect to for this session.
    #[serde(deserialize_with = "super::optional_vec", skip_serializing_if = "Option::is_none")]
    pub mcp_servers: Option<Vec<McpServer>>,
    /// The ID of the session to resume.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ResumeSessionResponse {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Initial session configuration options if supported by the Agent.
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub config_options: Option<Value>,
    /// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub models: Option<Option<SessionModelState>>,
    /// Initial mode state if supported by the Agent See protocol docs: [Session Modes](https://agentclientprotocol.com/protocol/session-modes)
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub modes: Option<Option<SessionModeState>>,
}

rt::string_enum! {
    /// The sender or recipient of messages and data in a conversation.
    pub enum Role {
        Assistant = "assistant",
        User = "user",
        ..Other
    }
}
impl Default for Role {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

/// The user selected one of the provided options.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SelectedPermissionOutcome {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The ID of the option the user selected.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub option_id: PermissionOptionId,
}

/// Session capabilities supported by the agent.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionCapabilities {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub close: Option<Option<SessionCloseCapabilities>>,
    /// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub fork: Option<Option<SessionForkCapabilities>>,
    /// Whether the agent supports `session/list`.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub list: Option<Option<SessionListCapabilities>>,
    /// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub resume: Option<Option<SessionResumeCapabilities>>,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionCloseCapabilities {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionConfigBoolean {
    /// The current value of the boolean option.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub current_value: bool,
}

/// Unique identifier for a session configuration option value group.
pub type SessionConfigGroupId = String;

/// Unique identifier for a session configuration option.
pub type SessionConfigId = String;

/// A session configuration option selector and its current state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum SessionConfigOption {
    #[serde(rename = "select")]
    Select(SessionConfigSelect),
    #[serde(rename = "boolean")]
    Boolean(SessionConfigBoolean),
    /// A `type` this build does not know: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl SessionConfigOption {
    /// Its `type`, `""` without one.
    pub fn type_name(&self) -> &str {
        match self {
            Self::Select(_) => "select",
            Self::Boolean(_) => "boolean",
            Self::Unrecognized(value) => value.get("type").and_then(Value::as_str).unwrap_or(""),
        }
    }
}
impl Default for SessionConfigOption {
    fn default() -> Self {
        Self::Unrecognized(Value::Null)
    }
}

rt::string_enum! {
    /// Semantic category for a session configuration option.
    pub enum SessionConfigOptionCategory {
        Mode = "mode",
        Model = "model",
        ThoughtLevel = "thought_level",
        ..Other
    }
}
impl Default for SessionConfigOptionCategory {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

/// A single-value selector (dropdown) session configuration option payload.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionConfigSelect {
    /// The currently selected value.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub current_value: SessionConfigValueId,
    /// The set of selectable options.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub options: SessionConfigSelectOptions,
}

/// A group of possible values for a session configuration option.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionConfigSelectGroup {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Unique identifier for this group.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub group: SessionConfigGroupId,
    /// Human-readable label for this group.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
    /// The set of option values in this group.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub options: Vec<SessionConfigSelectOption>,
}

/// A possible value for a session configuration option.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionConfigSelectOption {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Optional description for this option value.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub description: Option<Option<String>>,
    /// Human-readable label for this option value.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
    /// Unique identifier for this option value.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub value: SessionConfigValueId,
}

/// Possible values for a session configuration option.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum SessionConfigSelectOptions {
    Options(Vec<SessionConfigSelectOption>),
    Groups(Vec<SessionConfigSelectGroup>),
}
impl Default for SessionConfigSelectOptions {
    fn default() -> Self {
        Self::Options(Vec::new())
    }
}
impl<'de> Deserialize<'de> for SessionConfigSelectOptions {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(d)?;
        let groups = value.get(0).is_some_and(|first| first.get("options").is_some());
        if groups { serde_json::from_value(value).map(Self::Groups) } else { serde_json::from_value(value).map(Self::Options) }.map_err(serde::de::Error::custom)
    }
}

/// Unique identifier for a session configuration option value.
pub type SessionConfigValueId = String;

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionForkCapabilities {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

/// A unique identifier for a conversation session between a client and agent.
pub type SessionId = String;

/// Information about a session returned by session/list
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionInfo {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The working directory for this session.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub cwd: String,
    /// Unique identifier for the session
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
    /// Human-readable title for the session
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub title: Option<Option<String>>,
    /// ISO 8601 timestamp of last activity
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<Option<String>>,
}

/// Update to session metadata.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionInfoUpdate {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Human-readable title for the session.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub title: Option<Option<String>>,
    /// ISO 8601 timestamp of last activity.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<Option<String>>,
}

/// Capabilities for the `session/list` method.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionListCapabilities {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

/// A mode the agent can operate in.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionMode {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub description: Option<Option<String>>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub id: SessionModeId,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
}

/// Unique identifier for a Session Mode.
pub type SessionModeId = String;

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionModelState {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The set of models that the Agent can use
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub available_models: Vec<ModelInfo>,
    /// The current model the Agent is in.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub current_model_id: ModelId,
}

/// The set of modes and the one currently active.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionModeState {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The set of modes that the Agent can operate in
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub available_modes: Vec<SessionMode>,
    /// The current mode the Agent is in.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub current_mode_id: SessionModeId,
}

/// Notification containing a session update from the agent.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionNotification {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The ID of the session this update pertains to.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
    /// The actual update content.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub update: SessionUpdate,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionResumeCapabilities {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

/// Different types of updates that can be sent during session processing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "sessionUpdate")]
pub enum SessionUpdate {
    #[serde(rename = "user_message_chunk")]
    UserMessageChunk(ContentChunk),
    #[serde(rename = "agent_message_chunk")]
    AgentMessageChunk(ContentChunk),
    #[serde(rename = "agent_thought_chunk")]
    AgentThoughtChunk(ContentChunk),
    #[serde(rename = "tool_call")]
    ToolCall(ToolCallUpdate),
    #[serde(rename = "tool_call_update")]
    ToolCallUpdate(ToolCallUpdate),
    #[serde(rename = "plan")]
    Plan(Plan),
    #[serde(rename = "available_commands_update")]
    AvailableCommandsUpdate(AvailableCommandsUpdate),
    #[serde(rename = "current_mode_update")]
    CurrentModeUpdate(CurrentModeUpdate),
    #[serde(rename = "config_option_update")]
    ConfigOptionUpdate(ConfigOptionUpdate),
    #[serde(rename = "session_info_update")]
    SessionInfoUpdate(SessionInfoUpdate),
    #[serde(rename = "usage_update")]
    UsageUpdate(UsageUpdate),
    /// A `sessionUpdate` this build does not know: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl SessionUpdate {
    /// Its `sessionUpdate`, `""` without one.
    pub fn session_update(&self) -> &str {
        match self {
            Self::UserMessageChunk(_) => "user_message_chunk",
            Self::AgentMessageChunk(_) => "agent_message_chunk",
            Self::AgentThoughtChunk(_) => "agent_thought_chunk",
            Self::ToolCall(_) => "tool_call",
            Self::ToolCallUpdate(_) => "tool_call_update",
            Self::Plan(_) => "plan",
            Self::AvailableCommandsUpdate(_) => "available_commands_update",
            Self::CurrentModeUpdate(_) => "current_mode_update",
            Self::ConfigOptionUpdate(_) => "config_option_update",
            Self::SessionInfoUpdate(_) => "session_info_update",
            Self::UsageUpdate(_) => "usage_update",
            Self::Unrecognized(value) => value.get("sessionUpdate").and_then(Value::as_str).unwrap_or(""),
        }
    }
}
impl Default for SessionUpdate {
    fn default() -> Self {
        Self::Unrecognized(Value::Null)
    }
}

rt::string_enum! {
    /// `SetSessionConfigOptionRequestBoolean.type`.
    pub enum SetSessionConfigOptionRequestBooleanType {
        Boolean = "boolean",
        ..Other
    }
}
impl Default for SetSessionConfigOptionRequestBooleanType {
    fn default() -> Self {
        Self::Boolean
    }
}

/// `SetSessionConfigOptionRequest` with `type`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SetSessionConfigOptionRequestBoolean {
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub r#type: SetSessionConfigOptionRequestBooleanType,
    /// The boolean value.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub value: bool,
}

/// `SetSessionConfigOptionRequest` without `type`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SetSessionConfigOptionRequestValue {
    /// The value ID.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub value: SessionConfigValueId,
}

/// Request parameters for setting a session configuration option.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum SetSessionConfigOptionRequest {
    /// With `type`.
    Boolean(SetSessionConfigOptionRequestBoolean),
    Value(SetSessionConfigOptionRequestValue),
}
impl Default for SetSessionConfigOptionRequest {
    fn default() -> Self {
        Self::Value(Default::default())
    }
}
impl<'de> Deserialize<'de> for SetSessionConfigOptionRequest {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(d)?;
        if value.get("type").is_some() { serde_json::from_value(value).map(Self::Boolean) } else { serde_json::from_value(value).map(Self::Value) }.map_err(serde::de::Error::custom)
    }
}

/// Response to `session/set_config_option` method.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SetSessionConfigOptionResponse {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The full set of configuration options and their current values.
    pub config_options: Value,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SetSessionModelRequest {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The ID of the model to set.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub model_id: ModelId,
    /// The ID of the session to set the model for.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SetSessionModelResponse {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

/// Request parameters for setting a session mode.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SetSessionModeRequest {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The ID of the mode to set.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub mode_id: SessionModeId,
    /// The ID of the session to set the mode for.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
}

/// Response to `session/set_mode` method.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SetSessionModeResponse {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

rt::string_enum! {
    /// Reasons why an agent stops processing a prompt turn.
    pub enum StopReason {
        EndTurn = "end_turn",
        MaxTokens = "max_tokens",
        MaxTurnRequests = "max_turn_requests",
        Refusal = "refusal",
        Cancelled = "cancelled",
        ..Other
    }
}
impl Default for StopReason {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

rt::string_enum! {
    /// String format types for string properties in elicitation schemas.
    pub enum StringFormat {
        Email = "email",
        Uri = "uri",
        Date = "date",
        DateTime = "date-time",
        ..Other
    }
}
impl Default for StringFormat {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

/// Schema for string properties in an elicitation form.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StringPropertySchema {
    /// Default value.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub default: Option<Option<String>>,
    /// Human-readable description.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub description: Option<Option<String>>,
    /// Enum values for untitled single-select enums.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub r#enum: Option<Option<Vec<String>>>,
    /// String format.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub format: Option<Option<StringFormat>>,
    /// Maximum string length.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub max_length: Option<Option<i64>>,
    /// Minimum string length.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub min_length: Option<Option<i64>>,
    /// Titled enum options for titled single-select enums.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub one_of: Option<Option<Vec<EnumOption>>>,
    /// Pattern the string must match.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub pattern: Option<Option<String>>,
    /// Optional title for the property.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub title: Option<Option<String>>,
}

/// Embed a terminal created with `terminal/create` by its id.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Terminal {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub terminal_id: String,
}

/// Exit status of a terminal command.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TerminalExitStatus {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The process exit code (may be null if terminated by signal).
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<Option<i64>>,
    /// The signal that terminated the process (may be null if exited normally).
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub signal: Option<Option<String>>,
}

/// Request to get the current output and status of a terminal.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TerminalOutputRequest {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The session ID for this request.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
    /// The ID of the terminal to get output from.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub terminal_id: String,
}

/// Response containing the terminal output and exit status.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TerminalOutputResponse {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Exit status if the command has completed.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub exit_status: Option<Option<TerminalExitStatus>>,
    /// The terminal output captured so far.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub output: String,
    /// Whether the output was truncated due to byte limits.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub truncated: bool,
}

/// Text provided to or from an LLM.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextContent {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Option<Annotations>>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub text: String,
}

/// Text-based resource contents.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TextResourceContents {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<Option<String>>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub text: String,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub uri: String,
}

/// Items definition for titled multi-select enum properties.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TitledMultiSelectItems {
    /// Titled enum options.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub any_of: Vec<EnumOption>,
}

/// Represents a tool call that the language model has requested.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ToolCall {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Content produced by the tool call.
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub content: Option<Value>,
    /// The category of tool being invoked.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub kind: Option<ToolKind>,
    /// File locations affected by this tool call.
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub locations: Option<Value>,
    /// Raw input parameters sent to the tool.
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub raw_input: Option<Value>,
    /// Raw output returned by the tool.
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub raw_output: Option<Value>,
    /// Current execution status of the tool call.
    #[serde(deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub status: Option<ToolCallStatus>,
    /// Human-readable title describing what the tool is doing.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub title: String,
    /// Unique identifier for this tool call within the session.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub tool_call_id: ToolCallId,
}

/// Content produced by a tool call.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ToolCallContent {
    #[serde(rename = "content")]
    Content(Content),
    #[serde(rename = "diff")]
    Diff(Diff),
    #[serde(rename = "terminal")]
    Terminal(Terminal),
    /// A `type` this build does not know: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl ToolCallContent {
    /// Its `type`, `""` without one.
    pub fn type_name(&self) -> &str {
        match self {
            Self::Content(_) => "content",
            Self::Diff(_) => "diff",
            Self::Terminal(_) => "terminal",
            Self::Unrecognized(value) => value.get("type").and_then(Value::as_str).unwrap_or(""),
        }
    }
}
impl Default for ToolCallContent {
    fn default() -> Self {
        Self::Unrecognized(Value::Null)
    }
}

/// Unique identifier for a tool call within a session.
pub type ToolCallId = String;

/// A file location being accessed or modified by a tool.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolCallLocation {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Optional line number within the file.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub line: Option<Option<i64>>,
    /// The file path being accessed or modified.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub path: String,
}

rt::string_enum! {
    /// Execution status of a tool call.
    pub enum ToolCallStatus {
        Pending = "pending",
        InProgress = "in_progress",
        Completed = "completed",
        Failed = "failed",
        ..Other
    }
}
impl Default for ToolCallStatus {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

/// An update to an existing tool call.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ToolCallUpdate {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Replace the content collection.
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub content: Option<Value>,
    /// Update the tool kind.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub kind: Option<Option<ToolKind>>,
    /// Replace the locations collection.
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub locations: Option<Value>,
    /// Update the raw input.
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub raw_input: Option<Value>,
    /// Update the raw output.
    #[serde(deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub raw_output: Option<Value>,
    /// Update the execution status.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub status: Option<Option<ToolCallStatus>>,
    /// Update the human-readable title.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub title: Option<Option<String>>,
    /// The ID of the tool call being updated.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub tool_call_id: ToolCallId,
}

rt::string_enum! {
    /// Categories of tools that can be invoked.
    ///
    /// The schema's `other` is `Other("other")`.
    pub enum ToolKind {
        Read = "read",
        Edit = "edit",
        Delete = "delete",
        Move = "move",
        Search = "search",
        Execute = "execute",
        Think = "think",
        Fetch = "fetch",
        SwitchMode = "switch_mode",
        ..Other
    }
}
impl Default for ToolKind {
    fn default() -> Self {
        Self::Other(String::new())
    }
}

/// All text that was typed after the command name is provided as input.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UnstructuredCommandInput {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// A hint to display when the input hasn't been provided yet
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub hint: String,
}

/// Items definition for untitled multi-select enum properties.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UntitledMultiSelectItems {
    /// Allowed enum values.
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub r#enum: Vec<String>,
    /// Item type discriminator.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub r#type: ElicitationStringType,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Usage {
    /// Total cache read tokens.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub cached_read_tokens: Option<Option<i64>>,
    /// Total cache write tokens.
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub cached_write_tokens: Option<Option<i64>>,
    /// Total input tokens across all turns.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub input_tokens: i64,
    /// Total output tokens across all turns.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub output_tokens: i64,
    /// Total thought/reasoning tokens
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub thought_tokens: Option<Option<i64>>,
    /// Sum of all token types across session.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub total_tokens: i64,
}

/// **UNSTABLE** This capability is not part of the spec yet, and may be removed or changed at any point.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UsageUpdate {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// Cumulative session cost (optional).
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub cost: Option<Option<Cost>>,
    /// Total context window size in tokens.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub size: i64,
    /// Tokens currently in context.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub used: i64,
}

/// Request to wait for a terminal command to exit.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WaitForTerminalExitRequest {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The session ID for this request.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
    /// The ID of the terminal to wait for.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub terminal_id: String,
}

/// Response containing the exit status of a terminal command.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WaitForTerminalExitResponse {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The process exit code (may be null if terminated by signal).
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<Option<i64>>,
    /// The signal that terminated the process (may be null if exited normally).
    #[serde(deserialize_with = "super::nullable", skip_serializing_if = "Option::is_none")]
    pub signal: Option<Option<String>>,
}

/// Request to write content to a text file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WriteTextFileRequest {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// The text content to write to the file.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub content: String,
    /// Absolute path to the file to write.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub path: String,
    /// The session ID for this request.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub session_id: SessionId,
}

/// Response to `fs/write_text_file`
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WriteTextFileResponse {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}
