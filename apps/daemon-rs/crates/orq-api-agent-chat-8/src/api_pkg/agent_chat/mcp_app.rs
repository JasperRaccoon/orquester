//! Port of packages/api/src/agent-chat/mcp-app.ts
//!
//! MCP Apps (https://github.com/modelcontextprotocol/ext-apps, spec 2026-01-26): an MCP tool can name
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

use orq_api_1::api_pkg::agent_chat::session_tools::{is_session_tools_server_name, session_tool_name_of_data};
use orq_api_agent_chat_6::api_pkg::agent_chat::html_render::{HTML_RENDER_KEY_DOWN_METHOD, HTML_RENDER_SHORTCUTS_METHOD};
use rt::serde_ext::{lenient, present};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::borrow::Cow;

pub const MCP_APP_PROTOCOL_VERSION: &str = "2026-01-26";
pub const MCP_APP_MIME_TYPE: &str = "text/html;profile=mcp-app";
/// The MCP extension id a client declares to receive UI resources (SEP-1724).
pub const MCP_APP_EXTENSION_ID: &str = "io.modelcontextprotocol/ui";
pub const MCP_APP_RESOURCE_SCHEME: &str = "ui://";

const MCP_APP_MIN_HEIGHT: i64 = 80;
pub const MCP_APP_DEFAULT_HEIGHT: i64 = 320;
pub const MCP_APP_MAX_HEIGHT: i64 = 2000;
/// Largest app document a thread stores (≤ 5 MiB).
pub const MCP_APP_MAX_HTML_BYTES: usize = 5 * 1024 * 1024;
/// Largest context one app may keep for the agent's next turn, in UTF-8 bytes.
pub const MCP_APP_MODEL_CONTEXT_MAX_BYTES: usize = 16 * 1024;
/// Largest JSON-RPC message a frame may post the host, in UTF-8 bytes.
pub const MCP_APP_MAX_MESSAGE_BYTES: usize = 256 * 1024;
/// How long a capture may take to read a resource before the call stays a plain row.
pub const MCP_APP_CAPTURE_TIMEOUT_MS: i64 = 15_000;

const MAX_DOMAINS: usize = 32;
/// Length bounds, in UTF-16 units.
const MAX_DOMAIN_LENGTH: usize = 256;
const MAX_NAME_LENGTH: usize = 256;
/// A `ui://` URI can carry a path and query; the reference stays bounded.
const MAX_RESOURCE_URI_LENGTH: usize = 4096;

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

/// An MCP `CallToolResult` as the bridge hands it to an app; also a peer's answer (`call-tool`), so an odd field costs only itself.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpAppCallToolResult {
    #[serde(default, deserialize_with = "lenient")]
    pub content: Vec<Value>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<Value>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    /// `_meta`.
    #[serde(rename = "_meta", default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

/// The original call an app replays: its arguments and, once known, its result.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpAppToolCall {
    #[serde(default, deserialize_with = "lenient")]
    pub arguments: Map<String, Value>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub result: Option<McpAppCallToolResult>,
}

/// A server or tool name: a string that is not blank and not too long.
fn as_name(value: Option<&Value>) -> Option<&str> {
    value?.as_str().filter(|name| !rt::str16::trim(name).is_empty() && rt::str16::len(name) <= MAX_NAME_LENGTH)
}

/// `scheme://[*.]host[:port]` split, lower-cased; `None` when not one.
struct SplitDomain {
    wildcard: bool,
    host: String,
}

fn split_domain(domain: &str) -> Option<SplitDomain> {
    let found = rt::re!(r"^(?:https?|wss?):\/\/(\*\.)?([^:/]+)(?::\d{1,5})?$", "i").exec(domain)?;
    Some(SplitDomain { wildcard: found.get(1).is_some(), host: found.str(2).to_lowercase() })
}

/// A host an app's frame must never be let reach: loopback, link-local and private addresses (the daemon, the user's own
/// network) and `.localhost` / `.local` names.
fn is_private_host(host: &str) -> bool {
    if host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local") {
        return true;
    }
    let Some(ipv4) = rt::re!(r"^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$").exec(host) else { return false };
    let (a, b) = (rt::num::number(ipv4.str(1)) as i64, rt::num::number(ipv4.str(2)) as i64);
    matches!((a, b), (0 | 10 | 127, _) | (100, 64..=127) | (169, 254) | (172, 16..=31) | (192, 168))
}

/// Only scheme-qualified origins, optionally with a leading `*.` subdomain wildcard, survive. Anything else (keywords,
/// paths, quotes, whitespace) could widen or break the generated policy, so it is dropped.
fn acceptable_domain(domain: &str) -> bool {
    if rt::str16::len(domain) > MAX_DOMAIN_LENGTH || !rt::re!(r"^(?:https?|wss?):\/\/(?:\*\.)?[a-z0-9-]+(?:\.[a-z0-9-]+)*(?::\d{1,5})?$", "i").test(domain) {
        return false;
    }
    let Some(parts) = split_domain(domain).filter(|parts| !is_private_host(&parts.host)) else { return false };
    // `*.com`: a wildcard over a whole top-level domain is no declaration at all.
    // `*.0.0.1`: one over the tail of an IPv4 address covers private addresses too.
    !parts.wildcard || (parts.host.contains('.') && !rt::re!(r"\.\d+$").test(&parts.host))
}

fn read_domains(value: Option<&Value>) -> Option<Vec<String>> {
    let domains: Vec<String> = value?.as_array()?.iter().filter_map(Value::as_str).filter(|domain| acceptable_domain(domain)).take(MAX_DOMAINS).map(str::to_owned).collect();
    (!domains.is_empty()).then_some(domains)
}

/// Whether an app's declared domains would let it reach `origin`: the Orquester origin its client runs on, or the daemon
/// it talks to. The snapshot's policy is fixed when it is captured, so a client refuses to frame such an app rather than
/// hand it a path to its own API. Matched by host, whatever the scheme or port; `false` for an `origin` that is no URL.
pub fn mcp_app_csp_reaches_origin(csp: Option<&McpAppCsp>, origin: &str) -> bool {
    let Ok(url) = rt::url::Url::parse(origin) else { return false };
    let host = url.hostname().to_lowercase();
    let Some(csp) = csp.filter(|_| !host.is_empty()) else { return false };
    [&csp.connect_domains, &csp.resource_domains, &csp.frame_domains, &csp.base_uri_domains]
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|domain| split_domain(domain))
        .any(|parts| if parts.wildcard { host.ends_with(&format!(".{}", parts.host)) } else { host == parts.host })
}

const CSP_KEYS: [&str; 4] = ["connectDomains", "resourceDomains", "frameDomains", "baseUriDomains"];

/// The well-formed part of a resource's declared `_meta.ui.csp`; `None` when nothing is.
pub fn read_mcp_app_csp(value: &Value) -> Option<McpAppCsp> {
    let record = value.as_object()?;
    let [connect_domains, resource_domains, frame_domains, base_uri_domains] = CSP_KEYS.map(|key| read_domains(record.get(key)));
    let csp = McpAppCsp { connect_domains, resource_domains, frame_domains, base_uri_domains };
    (csp != McpAppCsp::default()).then_some(csp)
}

/// The permissions a resource declared, each as the spec's empty object; `None` when there is none.
pub fn read_mcp_app_permissions(value: &Value) -> Option<McpAppPermissions> {
    let record = value.as_object()?;
    let declared = |key: &str| record.get(key).filter(|value| value.is_object()).map(|_| McpAppPermission {});
    let permissions = McpAppPermissions {
        camera: declared("camera"),
        microphone: declared("microphone"),
        geolocation: declared("geolocation"),
        clipboard_write: declared("clipboardWrite"),
    };
    (permissions != McpAppPermissions::default()).then_some(permissions)
}

/// Whether an attachment id is a stored HTML document's (`…-html`). TS takes `unknown`: for a loosely read value,
/// `value.as_str().is_some_and(is_mcp_app_attachment_id)`.
pub fn is_mcp_app_attachment_id(value: &str) -> bool {
    // `<thread segment>-<uuid>-html`: the attachment store's id shape, html only.
    rt::str16::len(value) <= 256
        && rt::re!(r"^[a-z0-9_]+(?:-[a-z0-9_]+)*-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}-html$", "i").test(value)
}

/// Whether a string is a `ui://` URI of a bounded length.
fn is_resource_uri(uri: &str) -> bool {
    uri.starts_with(MCP_APP_RESOURCE_SCHEME) && rt::str16::len(uri) <= MAX_RESOURCE_URI_LENGTH
}

/// A validated reference, or `None` when `value` is not one.
pub fn read_mcp_app_reference(value: &Value) -> Option<McpAppReference> {
    let record = value.as_object()?;
    let text = |key: &str| record.get(key).and_then(Value::as_str);
    // The stored page's policy is what the reference declares. A domain refused here is one that page can still reach, so
    // its app is not offered.
    let declared = CSP_KEYS.iter().filter_map(|key| record.get("csp")?.get(key)?.as_array()).flatten();
    if declared.into_iter().any(|domain| !domain.as_str().is_some_and(acceptable_domain)) {
        return None;
    }
    Some(McpAppReference {
        attachment_id: text("attachmentId").filter(|id| is_mcp_app_attachment_id(id))?.to_owned(),
        server: as_name(record.get("server"))?.to_owned(),
        tool: as_name(record.get("tool"))?.to_owned(),
        resource_uri: text("resourceUri").filter(|uri| is_resource_uri(uri))?.to_owned(),
        csp: record.get("csp").and_then(read_mcp_app_csp),
        permissions: record.get("permissions").and_then(read_mcp_app_permissions),
        prefers_border: record.get("prefersBorder").and_then(Value::as_bool),
    })
}

/// Whether two references name the same app, snapshot and policy.
pub fn mcp_app_references_equal(left: &McpAppReference, right: &McpAppReference) -> bool {
    left == right
}

/// A tool's `_meta.ui.resourceUri` (or the deprecated flat key `ui/resourceUri`), if it names a UI resource.
pub fn read_mcp_app_resource_uri(meta: &Value) -> Option<&str> {
    let record = meta.as_object()?;
    let nested = rt::json::get(meta, &["ui", "resourceUri"]).filter(|uri| !uri.is_null());
    nested.or_else(|| record.get("ui/resourceUri"))?.as_str().filter(|uri| is_resource_uri(uri))
}

/// Whether a tool's `_meta.ui.visibility` lets an app call it. The spec defaults to visible to both the model and apps, so
/// a tool with no `_meta` (`Value::Null`) is callable.
pub fn mcp_app_tool_callable_by_app(meta: &Value) -> bool {
    rt::json::get_array(meta, &["ui", "visibility"]).is_none_or(|visibility| visibility.iter().any(|to| to == "app"))
}

// --- The document ---

/// The Content-Security-Policy for an app document, per the spec's construction: undeclared origins stay blocked, and
/// nothing loads from the host's own origin (`'self'` would reach Orquester's API).
pub fn mcp_app_content_security_policy(csp: Option<&McpAppCsp>) -> String {
    let resources = csp.and_then(|csp| csp.resource_domains.as_ref()).map(|domains| domains.join(" ")).unwrap_or_default();
    let with_resources = |directive: &str| rt::str16::trim(&format!("{directive} {resources}")).to_owned();
    let list = |directive: &str, domains: Option<&Vec<String>>| match domains.filter(|domains| !domains.is_empty()) {
        Some(domains) => format!("{directive} {}", domains.join(" ")),
        None => format!("{directive} 'none'"),
    };
    [
        "default-src 'none'".to_owned(),
        with_resources("script-src 'unsafe-inline'"),
        with_resources("style-src 'unsafe-inline'"),
        with_resources("img-src data: blob:"),
        with_resources("font-src data:"),
        with_resources("media-src data: blob:"),
        list("connect-src", csp.and_then(|csp| csp.connect_domains.as_ref())),
        list("frame-src", csp.and_then(|csp| csp.frame_domains.as_ref())),
        "object-src 'none'".to_owned(),
        list("base-uri", csp.and_then(|csp| csp.base_uri_domains.as_ref())),
        "form-action 'none'".to_owned(),
    ]
    .join("; ")
}

fn escape_attribute(value: &str) -> String {
    value.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;")
}

/// Puts the app's policy at the top of its document as a CSP meta tag, ahead of any script. The serving route's `sandbox`
/// header already makes the origin opaque; browsers enforce both policies, so the document can only tighten this one,
/// never widen it.
pub fn inject_mcp_app_csp(html: &str, csp: Option<&McpAppCsp>) -> String {
    let meta = format!(r#"<meta http-equiv="Content-Security-Policy" content="{}">"#, escape_attribute(&mcp_app_content_security_policy(csp)));
    // After a leading doctype, so the document stays in standards mode; the parser moves the tag into the head it opens.
    insert_after(rt::re!(r"^\uFEFF?\s*<!doctype[^>]*>", "i"), html, &meta)
}

/// `html` with `markup` right after what `prefix` matches, or after a doctype of its own when it does not.
fn insert_after(prefix: &rt::Regex, html: &str, markup: &str) -> String {
    match prefix.exec(html) {
        Some(prefix) => format!("{}{markup}{}", prefix.text(), prefix.after()),
        None => format!("<!doctype html>{markup}{html}"),
    }
}

/// Anything injected into a snapshot goes after the doctype and CSP meta it starts with.
fn insert_after_policy(html: &str, script: &str) -> String {
    insert_after(rt::re!(r#"^\uFEFF?\s*<!doctype[^>]*>\s*(?:<meta http-equiv="Content-Security-Policy" content="[^"]*">)?"#, "i"), html, script)
}

/// Not MCP Apps: the captured document's own word, from its `pagehide`, that it is going away. A frame that navigates
/// keeps its window, so a page Orquester never served could otherwise talk to the bridge before the frame's second `load`
/// is seen; this arrives first (messages from one window are delivered in order), and the client stops the bridge on it.
pub const MCP_APP_UNLOAD_METHOD: &str = "orq/notifications/document-unloaded";

/// Whether a frame's message is the captured document's unload notice.
pub fn is_mcp_app_unload_notice(data: &Value) -> bool {
    let is = |key: &str, text: &str| rt::json::get_str(data, &[key]) == Some(text);
    is("jsonrpc", "2.0") && is("method", MCP_APP_UNLOAD_METHOD)
}

/// Installs the theme, unload ([`MCP_APP_UNLOAD_METHOD`]) and app-shortcut bootstrap before vendor scripts, right after
/// the document's policy. The frame has an opaque origin, so messages are authenticated by the parent window.
///
/// Not MCP Apps either: it passes on the app shortcuts the host names (`orq/notifications/shortcuts`) as
/// `orq/notifications/keydown`, only for a trusted key the app did not handle itself, outside text entry.
pub fn inject_mcp_app_theme_bootstrap(html: &str) -> String {
    // The parent is read at install, before any app script could shadow `window.parent`; a page kept in the back-forward
    // cache (`persisted`) is not going away, so it says nothing.
    let script = [
        r##"<script>(function(){var P=window.parent;window.addEventListener("pagehide",function(ev){if(ev&&ev.persisted)return;try{P.postMessage({jsonrpc:"2.0",method:"##,
        &rt::json::quote(MCP_APP_UNLOAD_METHOD),
        r##"},"*");}catch(e){}},true);window.addEventListener("message",function(e){if(e.source!==P)return;var m=e.data;if(!m||m.jsonrpc!=="2.0")return;var t=m.method==="ui/notifications/host-context-changed"?m.params&&m.params.theme:(m.id!==undefined&&m.method===undefined&&m.result&&m.result.hostContext?m.result.hostContext.theme:undefined);if(t==="light"||t==="dark")document.documentElement.style.colorScheme=t;});var K=[];window.addEventListener("message",function(e){if(e.source!==P)return;var m=e.data,p=m&&m.params;if(m&&m.jsonrpc==="2.0"&&m.method==="##,
        &rt::json::quote(HTML_RENDER_SHORTCUTS_METHOD),
        r##"&&p&&Array.isArray(p.shortcuts))K=p.shortcuts;});window.addEventListener("keydown",function(e){var t=e.composedPath?e.composedPath()[0]:e.target,l=(e.key||"").toLowerCase(),f,s=function(c){return c&&c.metaKey===e.metaKey&&c.ctrlKey===e.ctrlKey&&c.shiftKey===e.shiftKey&&c.altKey===e.altKey&&(c.key===l||(!!c.code&&c.code===e.code));};if(!e.isTrusted||e.isComposing||t&&(t.isContentEditable||/^(?:INPUT|TEXTAREA|SELECT)$/.test(t.tagName))||!K.some(s))return;f=function(v){window.removeEventListener("keydown",f);if(v!==e||e.defaultPrevented)return;e.preventDefault();try{P.postMessage({jsonrpc:"2.0",method:"##,
        &rt::json::quote(HTML_RENDER_KEY_DOWN_METHOD),
        r##",params:{key:e.key,code:e.code,metaKey:e.metaKey,ctrlKey:e.ctrlKey,shiftKey:e.shiftKey,altKey:e.altKey,repeat:e.repeat}},"*");}catch(x){}};window.addEventListener("keydown",f);setTimeout(function(){window.removeEventListener("keydown",f);});},true);})();</script>"##,
    ]
    .concat();
    insert_after_policy(html, &script)
}

/// Makes `document.cookie` behave like no cookies in an opaque document, where browsers throw instead: analytics
/// libraries often read cookies during startup.
pub fn inject_mcp_app_cookie_bootstrap(html: &str) -> String {
    insert_after_policy(
        html,
        r##"<script>(function(){try{void document.cookie;}catch(error){if(error&&error.name==="SecurityError"){Object.defineProperty(document,"cookie",{configurable:true,get:function(){return "";},set:function(){}});}}})();</script>"##,
    )
}

/// The iframe `allow` attribute for the permissions an app declared.
pub fn mcp_app_allow_attribute(permissions: Option<&McpAppPermissions>) -> String {
    let Some(permissions) = permissions else { return String::new() };
    [
        (permissions.camera, "camera"),
        (permissions.microphone, "microphone"),
        (permissions.geolocation, "geolocation"),
        (permissions.clipboard_write, "clipboard-write"),
    ]
    .into_iter()
    .filter_map(|(declared, feature)| declared.map(|_| feature))
    .collect::<Vec<_>>()
    .join("; ")
}

/// The height rounded as `Math.round` does and held to 80..=[`MCP_APP_MAX_HEIGHT`]; [`MCP_APP_DEFAULT_HEIGHT`] when not
/// finite.
pub fn clamp_mcp_app_height(height: f64) -> i64 {
    if !height.is_finite() {
        return MCP_APP_DEFAULT_HEIGHT;
    }
    rt::num::round_i64(rt::num::min(MCP_APP_MAX_HEIGHT as f64, rt::num::max(MCP_APP_MIN_HEIGHT as f64, height)))
}

/// A download-safe name for the snapshot: the tool's.
pub fn mcp_app_file_name(tool: &str) -> String {
    let name = rt::re!(r"[^\w.-]+", "g").replace(tool, "-");
    let name = rt::str16::slice(&name, 0, 80);
    format!("{}.html", if name.is_empty() { "app" } else { &name })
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

/// The UTF-8 text a base64 `blob` holds, as `TextDecoder` reads it (a leading BOM dropped, bad bytes U+FFFD); `None` when
/// it is not base64.
fn decode_base64(text: &str) -> Option<String> {
    let bytes = rt::base64::atob(text).ok()?;
    Some(String::from_utf8_lossy(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes)).into_owned())
}

/// The app's HTML document in a `resources/read` result's `contents`, with the `_meta.ui` the resource declared, prepared
/// for storing. Only `text/html;profile=mcp-app` content counts; a `blob` is base64 per MCP. Sizes are checked before
/// decoding, so an oversized resource is refused without first being copied.
pub fn read_mcp_app_document(contents: &Value, uri: &str) -> McpAppDocument {
    for content in contents.as_array().into_iter().flatten().filter_map(Value::as_object) {
        if content.get("uri").is_some_and(|named| named != uri) {
            continue;
        }
        let text = |key: &str| content.get(key).and_then(Value::as_str);
        if rt::re!(r"\s+", "g").replace(text("mimeType").unwrap_or_default(), "").to_lowercase() != MCP_APP_MIME_TYPE {
            continue;
        }
        let html = if let Some(text) = text("text") {
            if rt::str16::len(text) > MCP_APP_MAX_HTML_BYTES {
                return McpAppDocument::TooLarge;
            }
            Some(Cow::Borrowed(text))
        } else if let Some(blob) = text("blob") {
            if rt::str16::len(blob) > MCP_APP_MAX_HTML_BYTES.div_ceil(3) * 4 {
                return McpAppDocument::TooLarge;
            }
            decode_base64(blob).map(Cow::Owned)
        } else {
            None
        };
        let Some(html) = html.filter(|html| !rt::str16::trim(html).is_empty()) else { continue };
        if html.len() > MCP_APP_MAX_HTML_BYTES {
            return McpAppDocument::TooLarge;
        }
        let ui = |key: &str| rt::json::record(content.get("_meta")).and_then(|meta| rt::json::record(meta.get("ui"))).and_then(|ui| ui.get(key));
        let csp = ui("csp").and_then(read_mcp_app_csp);
        return McpAppDocument::Document {
            html: inject_mcp_app_cookie_bootstrap(&inject_mcp_app_theme_bootstrap(&inject_mcp_app_csp(&html, csp.as_ref()))),
            csp,
            permissions: ui("permissions").and_then(read_mcp_app_permissions),
            prefers_border: ui("prefersBorder").and_then(Value::as_bool),
        };
    }
    McpAppDocument::None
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
    let data = payload.as_object()?.get("data")?.as_object()?;
    let identity = |record: &Map<String, Value>, server: &str, tool: &str| {
        let (server, tool) = as_name(record.get(server)).zip(as_name(record.get(tool)))?;
        Some(McpCallIdentity { server: server.to_owned(), tool: tool.to_owned() })
    };
    for record in std::iter::once(data).chain(rt::json::record(data.get("item"))) {
        if let Some(call) = identity(record, "server", "tool") {
            return Some(call);
        }
    }
    let raw_output = rt::json::record(data.get("rawOutput")).filter(|raw| raw.get("type").and_then(Value::as_str) == Some("MCP"))?;
    identity(raw_output, "server_name", "tool_name")
}

/// The app a completed tool row carries (`data.mcpApp`), if any. The reference counts only when it names the very server
/// and tool the row's own call records: a server can only ever point at an app of its own. A row with no call identity
/// left is a slimmed one, whose `mcpApp` `slim` wrote only after this same check on the full row.
///
/// Orquester's own session tools are never an MCP App (their pages are the `visual` row, `html_render`): a row the
/// ingestion marked as a session tool's (`data.sessionTool`), or an app of a session-tools server, as the adapter says
/// (`data.sessionToolsServer`), else by its spelling, has none.
pub fn mcp_app_reference_of_activity_payload(payload: &Value) -> Option<McpAppReference> {
    let data = payload.as_object()?.get("data")?;
    let mcp_app = data.as_object()?.get("mcpApp")?;
    if session_tool_name_of_data(data).is_some() {
        return None;
    }
    let reference = read_mcp_app_reference(mcp_app)?;
    // The adapter's word on whose server the call went to, where it gave one (Codex: a user's own `orquester` beside ours
    // is NOT ours); the spelling only for rows written without it.
    let ours = data.get("sessionToolsServer").and_then(Value::as_bool).unwrap_or_else(|| is_session_tools_server_name(&reference.server));
    if ours || mcp_call_of_activity_payload(payload).is_some_and(|call| call.server != reference.server || call.tool != reference.tool) {
        return None;
    }
    Some(reference)
}

/// A `CallToolResult` as the MCP Apps SDK accepts it: absent fields absent, never null.
pub fn normalize_mcp_app_tool_result(value: &Value) -> McpAppCallToolResult {
    let object = |key: &str| value.get(key).filter(|entry| entry.is_object()).cloned();
    McpAppCallToolResult {
        content: value.get("content").and_then(Value::as_array).cloned().unwrap_or_default(),
        structured_content: object("structuredContent"),
        is_error: (value.get("isError") == Some(&Value::Bool(true))).then_some(true),
        meta: object("_meta"),
    }
}

/// ACP content blocks (`{type: "content", content: {...}}`) as MCP content.
fn acp_content_blocks(value: Option<&Value>) -> Option<Vec<Value>> {
    let content = |entry: &Value| {
        let record = entry.as_object().filter(|record| record.get("type").and_then(Value::as_str) == Some("content"))?;
        record.get("content").filter(|content| content.is_object()).cloned()
    };
    let blocks: Vec<Value> = value?.as_array()?.iter().filter_map(content).collect();
    (!blocks.is_empty()).then_some(blocks)
}

/// The original call a full tool row records, for the app's `ui/notifications/tool-input` and `…/tool-result`:
/// - Codex: `data.arguments`, `data.result` (`{content, structuredContent, _meta}`);
/// - Grok: `data.rawInput.tool_input`, and as the result the text its CLI kept (`data.rawOutput.output.OkayOutput`) or the
///   ACP content blocks: Grok folds `structuredContent` into that text and drops `_meta`.
pub fn mcp_app_tool_call_of_activity_payload(payload: &Value) -> McpAppToolCall {
    let data = payload.get("data").unwrap_or(&Value::Null);
    let object = |path: &[&str]| rt::json::get(data, path).filter(|value| value.is_object());
    let arguments = rt::json::get_object(data, &["arguments"])
        .or_else(|| rt::json::get_object(data, &["item", "arguments"]))
        .or_else(|| rt::json::get_object(data, &["rawInput", "tool_input"]))
        .cloned()
        .unwrap_or_default();
    let result = if let Some(codex_result) = object(&["result"]).or_else(|| object(&["item", "result"])) {
        Some(normalize_mcp_app_tool_result(codex_result))
    } else if let Some(okay) = rt::json::get_str(data, &["rawOutput", "output", "OkayOutput"]) {
        Some(McpAppCallToolResult { content: vec![json!({ "type": "text", "text": okay })], ..Default::default() })
    } else {
        acp_content_blocks(data.get("content")).map(|content| McpAppCallToolResult { content, ..Default::default() })
    };
    McpAppToolCall { arguments, result }
}

#[cfg(test)]
#[path = "mcp_app_test.rs"]
mod mcp_app_test;
