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
    #[serde(deserialize_with = "rt::serde_ext::lenient_list", skip_serializing_if = "Option::is_none")]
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
    #[serde(deserialize_with = "rt::serde_ext::lenient_list", skip_serializing_if = "Option::is_none")]
    pub auth_methods: Option<Vec<AuthMethod>>,
    /// The protocol version the client specified if supported by the agent, or the latest protocol version supported by the agent.
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub protocol_version: ProtocolVersion,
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

/// Embed a terminal created with `terminal/create` by its id.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Terminal {
    #[serde(rename = "_meta", deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    #[serde(deserialize_with = "rt::serde_ext::lenient")]
    pub terminal_id: String,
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
