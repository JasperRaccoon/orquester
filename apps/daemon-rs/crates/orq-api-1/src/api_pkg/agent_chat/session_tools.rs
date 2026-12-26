//! Port of packages/api/src/agent-chat/session-tools.ts
//!
//! Session tools as the timeline sees them. Every agent-chat agent gets an MCP server named `orquester` whose tools
//! run in the daemon; a call to one is an ordinary `mcp_tool_call` activity. This is the provider-neutral reading of
//! one. Each harness spells the tool its own way:
//! - Claude: `mcp__orquester__<tool>` (`data.toolName`);
//! - Codex: `{server: "orquester", tool}`, or, in a chat whose Codex config already has a server named `orquester`,
//!   `orquester_session` (then `orquester_session_2`, …): Codex merges same-named overrides, so ours takes the next
//!   free name. The adapter says which server is ours on each live row (`data.sessionToolsServer`); a replayed row is
//!   read by its spelling;
//! - Grok: `orquester__<tool>` (`data.vendorTool`), or its `use_tool` meta-tool with that key in `data.rawInput.tool_name`;
//! - OpenCode: `orquester-<16 hex>_<tool>` (`data.tool`): one server per thread on a shared `opencode serve`.
use indexmap::IndexSet;
use rt::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::sync::LazyLock;

/// The MCP server name every provider is given.
pub const SESSION_TOOLS_SERVER_NAME: &str = "orquester";

/// Codex's name for our server where its config already has an `orquester` (see the header).
pub const CODEX_SESSION_TOOLS_ALTERNATE_NAME: &str = "orquester_session";

/// `orquester_session`, `orquester_session_2`, …
pub static CODEX_SESSION_TOOLS_ALTERNATE_PATTERN: LazyLock<&'static Regex> = LazyLock::new(|| rt::re!(r"^orquester_session(?:_[1-9][0-9]{0,3})?$"));

/// A bare session-tool name: what tool descriptions and instructions use.
pub static SESSION_TOOL_NAME_PATTERN: LazyLock<&'static Regex> = LazyLock::new(|| rt::re!(r"^[a-z][a-z0-9_]{0,47}$"));

/// OpenCode's per-thread server name. The fixed width is load-bearing: a permission pattern `orquester-<key>_*` can
/// then never match another thread's server, as a shorter key that is a prefix of a longer one would.
pub static OPENCODE_SESSION_TOOLS_SERVER_PATTERN: LazyLock<&'static Regex> = LazyLock::new(|| rt::re!(r"^orquester-[0-9a-f]{16}$"));

/// Grok's meta-tool that calls an MCP tool by its qualified catalog key (`rawInput.tool_name`).
pub const GROK_USE_TOOL_NAME: &str = "use_tool";

/// The bare tool name a provider-visible spelling names, or `None` for any other tool. TS takes `unknown`:
/// for a loosely read value, `value.as_str().and_then(parse_session_tool_name)`.
pub fn parse_session_tool_name(name: &str) -> Option<&str> {
    todo!()
}

/// True for the `orquester` server under any provider's spelling of it (TS: false for a non-string).
pub fn is_session_tools_server_name(server: &str) -> bool {
    todo!()
}

/// The bare session-tool name a PROVIDER's activity data spells: spelling only, no provenance (a user's own server
/// named `orquester` spells its tools the same way). The host's ingestion uses it, with the names it registered, to
/// stamp [`SessionToolMarker`]; nothing downstream reads the spelling.
pub fn session_tool_name_from_provider_data(data: &Value) -> Option<&str> {
    todo!()
}

/// What the host's ingestion stamps at `data.sessionTool` on its own session tools' rows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionToolMarker {
    /// The bare tool name.
    pub name: String,
}

/// The bare session-tool name of a row, read ONLY from the provenance marker the host's ingestion stamped
/// (`data.sessionTool`), never inferred from the spelling. `None` for every other call.
pub fn session_tool_name_of_data(data: &Value) -> Option<&str> {
    todo!()
}

/// `data` with the provenance marker stamped when it names one of the tools the host registered; `Cow::Borrowed`
/// is TS's "`data` unchanged" (`marked === data`).
pub fn session_tool_marked_data<'a>(data: &'a Value, registered: &IndexSet<String>) -> Cow<'a, Value> {
    todo!()
}

/// The structured result fields of a session tool the UI renders from, kept through slimming so a row never fetches
/// its full item to render them. A toolkit whose result carries such a field adds its key here.
pub const SESSION_TOOL_REFERENCE_KEYS: &[&str] = &[
    // `DeviceToolReference`.
    "deviceRef",
    // `DesktopToolReference`.
    "desktopRef",
    // `HtmlRenderReference`.
    "htmlRender",
    // `ImageToolReference`: stored attachment ids, never bytes.
    "imageRef",
    // `request_secret`: name, purpose and outcome, never the value.
    "secretRequest",
    // `ThreadToolReference`.
    "threadRef",
    // `ToolApprovalReference`: never arguments or card secrets.
    "toolApproval",
];

/// One kept reference field may take this much JSON (UTF-8 bytes); a bigger one is dropped, never cut.
pub const SESSION_TOOL_REFERENCE_MAX_BYTES: usize = 4 * 1024;

/// The reference fields of `keys` (TS default: [`SESSION_TOOL_REFERENCE_KEYS`]) a session tool's row carries, each kept
/// whole when its JSON is at most [`SESSION_TOOL_REFERENCE_MAX_BYTES`]. A row slimmed before answers what that slim
/// kept (`data.sessionTool.references`); otherwise the provider's result is read. `None` when none survives.
pub fn session_tool_references(data: &Map<String, Value>, keys: &[&str]) -> Option<Map<String, Value>> {
    todo!()
}

/// What a slimmed session-tool row carries at `data.sessionTool`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionToolRowData {
    /// The bare tool name.
    pub name: String,
    /// The kept reference fields ([`SESSION_TOOL_REFERENCE_KEYS`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub references: Option<Map<String, Value>>,
}

/// `data.sessionTool` for a slimmed row, or `None` for a call to any other tool. `keys`: TS default
/// [`SESSION_TOOL_REFERENCE_KEYS`].
pub fn project_session_tool_data(data: &Map<String, Value>, keys: &[&str]) -> Option<SessionToolRowData> {
    todo!()
}

/// A string in a session tool's persisted result is cut past this many UTF-8 bytes. The tools' own JSON results stay
/// under the daemon's 60 000-byte cap, so a reference is never cut.
pub const SESSION_TOOL_PERSISTED_STRING_MAX_BYTES: usize = 64 * 1024;

/// A run of base64 at least this long (UTF-16 units) is dropped whole wherever it sits in a string.
pub const SESSION_TOOL_BASE64_RUN_MIN_CHARS: usize = 4096;

/// `value` with every base64 run of [`SESSION_TOOL_BASE64_RUN_MIN_CHARS`]+ characters (and up to two `=` of padding)
/// replaced by a marker, in one linear pass. `Cow::Borrowed` when nothing is dropped.
pub fn drop_base64_runs(value: &str) -> Cow<'_, str> {
    todo!()
}

/// A session tool's row data as the host persists it (`events.ndjson`): the bytes of every image in its result
/// dropped, and any other string past [`SESSION_TOOL_PERSISTED_STRING_MAX_BYTES`] cut. The call's arguments are kept
/// as written. `Cow::Borrowed` when nothing changed.
pub fn bound_session_tool_data(data: &Value) -> Cow<'_, Value> {
    todo!()
}
