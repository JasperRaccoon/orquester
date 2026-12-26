//! Port of packages/api/src/agent-chat/mcp-app.ts
//!
//! MCP Apps (https://github.com/modelcontextprotocol/ext-apps, spec 2026-01-26; spec 2026-10-14 §3): an MCP tool can name
//! a `ui://` HTML resource that hosts render as an interactive view of its result. The adapter whose provider exposes
//! that resource (Codex, Grok) snapshots it when the call completes, stores it as a thread attachment (id suffix `-html`,
//! served by the agent-visuals route), and writes an [`McpAppReference`] on the completed tool row as `data.mcpApp`. The
//! client frames the snapshot and speaks the MCP Apps JSON-RPC bridge with it; the app's own `tools/call` and
//! `resources/read` go back through the thread's live provider session, to its own server only.
//!
//! From T3 Code (MIT): `packages/shared/src/mcpApp.ts` and `apps/server/src/mcpApps/McpAppSnapshot.ts`, plus Orquester's
//! per-provider readers of the tool row. Pure: the host (capture, request checks) and `slim` read one copy.
//!
//! Where TS takes an `unknown`, `undefined` is `Value::Null` here: the same answer.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const MCP_APP_PROTOCOL_VERSION: &str = "2026-01-26";
pub const MCP_APP_MIME_TYPE: &str = "text/html;profile=mcp-app";
/// The MCP extension id a client declares to receive UI resources (SEP-1724).
pub const MCP_APP_EXTENSION_ID: &str = "io.modelcontextprotocol/ui";
pub const MCP_APP_RESOURCE_SCHEME: &str = "ui://";

const MCP_APP_MIN_HEIGHT: i64 = 80;
pub const MCP_APP_DEFAULT_HEIGHT: i64 = 320;
pub const MCP_APP_MAX_HEIGHT: i64 = 2000;
/// Largest app document a thread stores (spec §3: ≤ 5 MiB).
pub const MCP_APP_MAX_HTML_BYTES: usize = 5 * 1024 * 1024;
/// Largest context one app may keep for the agent's next turn, in UTF-8 bytes.
pub const MCP_APP_MODEL_CONTEXT_MAX_BYTES: usize = 16 * 1024;
/// Largest JSON-RPC message a frame may post the host, in UTF-8 bytes.
pub const MCP_APP_MAX_MESSAGE_BYTES: usize = 256 * 1024;
/// How long a capture may take to read a resource before the call stays a plain row.
pub const MCP_APP_CAPTURE_TIMEOUT_MS: i64 = 15_000;

/// `_meta.ui.csp` on a UI resource: origins the app needs, by kind.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpAppCsp {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connect_domains: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_domains: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_domains: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_uri_domains: Option<Vec<String>>,
}

/// One declared permission: the spec's empty object, `{}` (TS: `Record<string, never>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct McpAppPermission {}

/// `_meta.ui.permissions` on a UI resource.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpAppPermissions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera: Option<McpAppPermission>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub microphone: Option<McpAppPermission>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geolocation: Option<McpAppPermission>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clipboard_write: Option<McpAppPermission>,
}

/// What a completed tool row carries (`data.mcpApp`) so a client can host its app.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpAppReference {
    /// The snapshot: a thread attachment id ending in `-html`, naming its own thread.
    pub attachment_id: String,
    /// The MCP server the tool belongs to, as the provider names it.
    pub server: String,
    pub tool: String,
    pub resource_uri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub csp: Option<McpAppCsp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<McpAppPermissions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefers_border: Option<bool>,
}

/// An MCP `CallToolResult` as the bridge hands it to an app.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpAppCallToolResult {
    #[serde(default)]
    pub content: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    /// `_meta`.
    #[serde(rename = "_meta", default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

/// The original call an app replays: its arguments and, once known, its result.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpAppToolCall {
    pub arguments: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<McpAppCallToolResult>,
}

/// Whether an app's declared domains would let it reach `origin`: the Orquester origin its client runs on, or the daemon
/// it talks to. The snapshot's policy is fixed when it is captured, so a client refuses to frame such an app rather than
/// hand it a path to its own API. Matched by host, whatever the scheme or port; `false` for an `origin` that is no URL.
pub fn mcp_app_csp_reaches_origin(csp: Option<&McpAppCsp>, origin: &str) -> bool {
    todo!()
}

/// The well-formed part of a resource's declared `_meta.ui.csp`; `None` when nothing is.
pub fn read_mcp_app_csp(value: &Value) -> Option<McpAppCsp> {
    todo!()
}

/// The permissions a resource declared, each as the spec's empty object; `None` when there is none.
pub fn read_mcp_app_permissions(value: &Value) -> Option<McpAppPermissions> {
    todo!()
}

/// Whether an attachment id is a stored HTML document's (`…-html`). TS takes `unknown`: for a loosely read value,
/// `value.as_str().is_some_and(is_mcp_app_attachment_id)`.
pub fn is_mcp_app_attachment_id(value: &str) -> bool {
    todo!()
}

/// A validated reference, or `None` when `value` is not one.
pub fn read_mcp_app_reference(value: &Value) -> Option<McpAppReference> {
    todo!()
}

/// Whether two references name the same app, snapshot and policy.
pub fn mcp_app_references_equal(left: &McpAppReference, right: &McpAppReference) -> bool {
    left == right
}

/// A tool's `_meta.ui.resourceUri` (or the deprecated flat key `ui/resourceUri`), if it names a UI resource.
pub fn read_mcp_app_resource_uri(meta: &Value) -> Option<&str> {
    todo!()
}

/// Whether a tool's `_meta.ui.visibility` lets an app call it. The spec defaults to visible to both the model and apps, so
/// a tool with no `_meta` (`Value::Null`) is callable.
pub fn mcp_app_tool_callable_by_app(meta: &Value) -> bool {
    todo!()
}

// --- The document ---

/// The Content-Security-Policy for an app document, per the spec's construction: undeclared origins stay blocked, and
/// nothing loads from the host's own origin (`'self'` would reach Orquester's API).
pub fn mcp_app_content_security_policy(csp: Option<&McpAppCsp>) -> String {
    todo!()
}

/// Puts the app's policy at the top of its document as a CSP meta tag, ahead of any script. The serving route's `sandbox`
/// header already makes the origin opaque; browsers enforce both policies, so the document can only tighten this one,
/// never widen it.
pub fn inject_mcp_app_csp(html: &str, csp: Option<&McpAppCsp>) -> String {
    todo!()
}

/// Not MCP Apps: the captured document's own word, from its `pagehide`, that it is going away. A frame that navigates
/// keeps its window, so a page Orquester never served could otherwise talk to the bridge before the frame's second `load`
/// is seen; this arrives first (messages from one window are delivered in order), and the client stops the bridge on it.
pub const MCP_APP_UNLOAD_METHOD: &str = "orq/notifications/document-unloaded";

/// Whether a frame's message is the captured document's unload notice.
pub fn is_mcp_app_unload_notice(data: &Value) -> bool {
    todo!()
}

/// Installs the theme, unload ([`MCP_APP_UNLOAD_METHOD`]) and app-shortcut bootstrap before vendor scripts, right after
/// the document's policy. The frame has an opaque origin, so messages are authenticated by the parent window.
///
/// Not MCP Apps either: it passes on the app shortcuts the host names (`orq/notifications/shortcuts`) as
/// `orq/notifications/keydown`, only for a trusted key the app did not handle itself, outside text entry.
pub fn inject_mcp_app_theme_bootstrap(html: &str) -> String {
    todo!()
}

/// Makes `document.cookie` behave like no cookies in an opaque document, where browsers throw instead: analytics
/// libraries often read cookies during startup.
pub fn inject_mcp_app_cookie_bootstrap(html: &str) -> String {
    todo!()
}

/// The iframe `allow` attribute for the permissions an app declared.
pub fn mcp_app_allow_attribute(permissions: Option<&McpAppPermissions>) -> String {
    todo!()
}

/// The height rounded as `Math.round` does and held to 80..=[`MCP_APP_MAX_HEIGHT`]; [`MCP_APP_DEFAULT_HEIGHT`] when not
/// finite.
pub fn clamp_mcp_app_height(height: f64) -> i64 {
    todo!()
}

/// A download-safe name for the snapshot: the tool's.
pub fn mcp_app_file_name(tool: &str) -> String {
    todo!()
}

/// The outcome of reading a `resources/read` result for an app's document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum McpAppDocument {
    Document {
        /// The prepared document: CSP meta and bootstraps first, the app after.
        html: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        csp: Option<McpAppCsp>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        permissions: Option<McpAppPermissions>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prefers_border: Option<bool>,
    },
    /// The resource is an app document over [`MCP_APP_MAX_HTML_BYTES`].
    TooLarge,
    /// No `text/html;profile=mcp-app` content with a body for this URI.
    None,
}

/// The app's HTML document in a `resources/read` result's `contents`, with the `_meta.ui` the resource declared, prepared
/// for storing. Only `text/html;profile=mcp-app` content counts; a `blob` is base64 per MCP. Sizes are checked before
/// decoding, so an oversized resource is refused without first being copied.
pub fn read_mcp_app_document(contents: &Value, uri: &str) -> McpAppDocument {
    todo!()
}

// --- The tool row ---

/// The server and tool of an MCP call (TS: the inline type `{ server; tool }`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpCallIdentity {
    pub server: String,
    pub tool: String,
}

/// The MCP call a full (unslimmed) tool row records, as each exposing provider's adapter ingests it:
/// - Codex `mcpToolCall`: `data.server` + `data.tool` (or the same on `data.item`);
/// - Grok `use_tool`: `data.rawOutput` `{type: "MCP", server_name, tool_name}`.
///
/// `None` when the row names no MCP call in either layout, which a slimmed row does not (`slim` keeps the reference only
/// after this check).
pub fn mcp_call_of_activity_payload(payload: &Value) -> Option<McpCallIdentity> {
    todo!()
}

/// The app a completed tool row carries (`data.mcpApp`), if any. The reference counts only when it names the very server
/// and tool the row's own call records: a server can only ever point at an app of its own. A row with no call identity
/// left is a slimmed one, whose `mcpApp` `slim` wrote only after this same check on the full row.
///
/// Orquester's own session tools are never an MCP App (their pages are the `visual` row, `html_render`): a row the
/// ingestion marked as a session tool's (`data.sessionTool`), or an app of a session-tools server, as the adapter says
/// (`data.sessionToolsServer`), else by its spelling, has none.
pub fn mcp_app_reference_of_activity_payload(payload: &Value) -> Option<McpAppReference> {
    todo!()
}

/// A `CallToolResult` as the MCP Apps SDK accepts it: absent fields absent, never null.
pub fn normalize_mcp_app_tool_result(value: &Value) -> McpAppCallToolResult {
    todo!()
}

/// The original call a full tool row records, for the app's `ui/notifications/tool-input` and `…/tool-result`:
/// - Codex: `data.arguments`, `data.result` (`{content, structuredContent, _meta}`);
/// - Grok: `data.rawInput.tool_input`, and as the result the text its CLI kept (`data.rawOutput.output.OkayOutput`) or the
///   ACP content blocks: Grok folds `structuredContent` into that text and drops `_meta`.
pub fn mcp_app_tool_call_of_activity_payload(payload: &Value) -> McpAppToolCall {
    todo!()
}
