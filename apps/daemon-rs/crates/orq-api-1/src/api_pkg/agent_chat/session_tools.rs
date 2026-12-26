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

static SPELLINGS: LazyLock<[&'static Regex; 4]> = LazyLock::new(|| {
    [
        rt::re!(r"^mcp__orquester__([a-z][a-z0-9_]{0,47})$"),
        rt::re!(r"^orquester__([a-z][a-z0-9_]{0,47})$"),
        rt::re!(r"^orquester\.([a-z][a-z0-9_]{0,47})$"),
        rt::re!(r"^orquester-[0-9a-f]{16}_([a-z][a-z0-9_]{0,47})$"),
    ]
});

/// Grok's meta-tool that calls an MCP tool by its qualified catalog key (`rawInput.tool_name`).
pub const GROK_USE_TOOL_NAME: &str = "use_tool";

/// The bare tool name a provider-visible spelling names, or `None` for any other tool. TS takes `unknown`:
/// for a loosely read value, `value.as_str().and_then(parse_session_tool_name)`.
pub fn parse_session_tool_name(name: &str) -> Option<&str> {
    SPELLINGS.iter().find_map(|spelling| spelling.exec(name)).map(|found| found.str(1))
}

/// True for the `orquester` server under any provider's spelling of it (TS: false for a non-string).
pub fn is_session_tools_server_name(server: &str) -> bool {
    server == SESSION_TOOLS_SERVER_NAME || OPENCODE_SESSION_TOOLS_SERVER_PATTERN.test(server) || CODEX_SESSION_TOOLS_ALTERNATE_PATTERN.test(server)
}

/// The bare session-tool name a PROVIDER's activity data spells: spelling only, no provenance (a user's own server
/// named `orquester` spells its tools the same way). The host's ingestion uses it, with the names it registered, to
/// stamp [`SessionToolMarker`]; nothing downstream reads the spelling.
pub fn session_tool_name_from_provider_data(data: &Value) -> Option<&str> {
    let record = data.as_object()?;
    let item = rt::json::record(record.get("item"));
    for holder in std::iter::once(record).chain(item) {
        let text = |key: &str| holder.get(key).and_then(Value::as_str);
        // Codex names the server apart: then only the server says whose tool it is, or the adapter, which knows which
        // server is ours in a chat where a user's own is named `orquester` too.
        if let Some(server) = text("server") {
            if holder.get("sessionToolsServer") == Some(&Value::Bool(false)) {
                continue;
            }
            if is_session_tools_server_name(server) {
                if let Some(tool) = text("tool").filter(|tool| SESSION_TOOL_NAME_PATTERN.test(tool)) {
                    return Some(tool);
                }
            }
            continue;
        }
        for key in ["toolName", "vendorTool", "tool"] {
            if let Some(parsed) = text(key).and_then(parse_session_tool_name) {
                return Some(parsed);
            }
        }
        // Grok's `use_tool`: the called tool is its argument, never the row's own name. Read only on a row the adapter
        // says is `use_tool` (`vendorTool`, kept on every frame of the call), never off any tool's arguments.
        if let Some(raw_input) = rt::json::record(holder.get("rawInput")).filter(|_| text("vendorTool") == Some(GROK_USE_TOOL_NAME)) {
            if let Some(parsed) = raw_input.get("tool_name").and_then(Value::as_str).and_then(parse_session_tool_name) {
                return Some(parsed);
            }
        }
    }
    None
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
    name_of_record(data.as_object()?)
}

fn name_of_record(data: &Map<String, Value>) -> Option<&str> {
    let name = rt::json::record(data.get("sessionTool"))?.get("name")?.as_str()?;
    SESSION_TOOL_NAME_PATTERN.test(name).then_some(name)
}

/// `data` with the provenance marker stamped when it names one of the tools the host registered; `Cow::Borrowed`
/// is TS's "`data` unchanged" (`marked === data`).
pub fn session_tool_marked_data<'a>(data: &'a Value, registered: &IndexSet<String>) -> Cow<'a, Value> {
    let Some(record) = data.as_object().filter(|_| !registered.is_empty()) else { return Cow::Borrowed(data) };
    let Some(name) = session_tool_name_from_provider_data(data).filter(|name| registered.contains(*name)) else { return Cow::Borrowed(data) };
    let mut marked = record.clone();
    marked.insert("sessionTool".to_owned(), rt::json::to_value(&SessionToolMarker { name: name.to_owned() }));
    Cow::Owned(Value::Object(marked))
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

/// Result text is only parsed for references below this size (UTF-16 units).
const REFERENCE_SCAN_MAX_CHARS: usize = 256 * 1024;

/// How deep the result walk goes: wrapper → blocks → block → nested block → parsed text.
const REFERENCE_SCAN_MAX_DEPTH: usize = 6;

/// The fields of a result layout the walk descends into, in order: an MCP `CallToolResult`'s `structuredContent`
/// (Codex keeps it) and `content` blocks, a Claude `tool_result`'s `content` (a string or blocks), an ACP content
/// block's `content` wrapper, a text block's `text`, Grok's `use_tool` `rawOutput` (`{type: "MCP", output:
/// {OkayOutput}}`, the text alone: fixtures 32, 33) and an `output` string (OpenCode).
const RESULT_WRAPPER_KEYS: [&str; 5] = ["structuredContent", "content", "text", "output", "OkayOutput"];

/// `text` parsed as JSON, when that is an object.
fn parsed_object_of(text: &str) -> Option<Value> {
    rt::json::parse(text).ok().filter(Value::is_object)
}

/// The structured object a session tool's result carries: the first object, in whichever layout the provider
/// recorded, that holds one of `keys`. The daemon writes it both as `structuredContent` and as a JSON text block;
/// Claude's `tool_result`, OpenCode's output and Grok's `rawOutput.output.OkayOutput` keep only the text.
fn structured_result_of<'a>(value: Option<&'a Value>, keys: &[&str], depth: usize) -> Option<Cow<'a, Map<String, Value>>> {
    if depth > REFERENCE_SCAN_MAX_DEPTH {
        return None;
    }
    match value? {
        Value::String(value) => {
            let text = rt::str16::trim(value);
            if rt::str16::len(text) > REFERENCE_SCAN_MAX_CHARS {
                return None;
            }
            if text.starts_with('{') {
                if let Some(whole) = parsed_object_of(text) {
                    return structured_result_of(Some(&whole), keys, depth + 1).map(|found| Cow::Owned(found.into_owned()));
                }
            }
            // Grok's `use_tool` joins a result's text blocks and its `structuredContent` (as JSON) one per line in
            // `OkayOutput` (fixture `32-mcp-use-tool-call.ndjson`): a session tool's `{…}\n{…}` is no one JSON value,
            // so each line that is one is tried, the last first.
            for line in text.split('\n').rev() {
                let line = rt::str16::trim(line);
                if line.starts_with('{') && line.len() < text.len() {
                    if let Some(parsed) = parsed_object_of(line) {
                        if let Some(found) = structured_result_of(Some(&parsed), keys, depth + 1) {
                            return Some(Cow::Owned(found.into_owned()));
                        }
                    }
                }
            }
            None
        }
        Value::Array(entries) => entries.iter().find_map(|entry| structured_result_of(Some(entry), keys, depth + 1)),
        Value::Object(record) => {
            if keys.iter().any(|key| record.contains_key(*key)) {
                return Some(Cow::Borrowed(record));
            }
            RESULT_WRAPPER_KEYS.iter().find_map(|key| structured_result_of(record.get(*key), keys, depth + 1))
        }
        _ => None,
    }
}

/// Where each provider records a call's result: Codex `data.item.result` or `data.result`; Claude and OpenCode
/// `data.result` (OpenCode also `data.state.output`); Grok `data.rawOutput` and its ACP `data.content`.
fn results_of_data(data: &Map<String, Value>) -> [Option<&Value>; 5] {
    [
        rt::json::record(data.get("item")).and_then(|item| item.get("result")),
        data.get("result"),
        rt::json::record(data.get("state")).and_then(|state| state.get("output")),
        data.get("rawOutput"),
        data.get("content"),
    ]
}

/// The reference fields of `keys` (TS default: [`SESSION_TOOL_REFERENCE_KEYS`]) a session tool's row carries, each kept
/// whole when its JSON is at most [`SESSION_TOOL_REFERENCE_MAX_BYTES`]. A row slimmed before answers what that slim
/// kept (`data.sessionTool.references`); otherwise the provider's result is read. `None` when none survives.
pub fn session_tool_references(data: &Map<String, Value>, keys: &[&str]) -> Option<Map<String, Value>> {
    if keys.is_empty() {
        return None;
    }
    let kept = rt::json::record(data.get("sessionTool")).and_then(|tool| rt::json::record(tool.get("references")));
    let mut structured: Option<Option<Cow<'_, Map<String, Value>>>> = None;
    let mut references = Map::new();
    for key in keys {
        let value = match kept.and_then(|kept| kept.get(*key)) {
            Some(value) => value,
            None => {
                let structured = structured.get_or_insert_with(|| results_of_data(data).into_iter().find_map(|result| structured_result_of(result, keys, 0)));
                let Some(value) = structured.as_deref().and_then(|structured| structured.get(*key)) else { continue };
                value
            }
        };
        if rt::json::stringify(value).len() <= SESSION_TOOL_REFERENCE_MAX_BYTES {
            references.insert((*key).to_owned(), value.clone());
        }
    }
    (!references.is_empty()).then_some(references)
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
    let name = name_of_record(data)?.to_owned();
    Some(SessionToolRowData { name, references: session_tool_references(data, keys) })
}

/// A string in a session tool's persisted result is cut past this many UTF-8 bytes. The tools' own JSON results stay
/// under the daemon's 60 000-byte cap, so a reference is never cut.
pub const SESSION_TOOL_PERSISTED_STRING_MAX_BYTES: usize = 64 * 1024;

/// A run of base64 at least this long (UTF-16 units) is dropped whole wherever it sits in a string.
pub const SESSION_TOOL_BASE64_RUN_MIN_CHARS: usize = 4096;

/// A data: URL longer than this (UTF-16 units) loses its bytes.
const DATA_URL_KEEP_CHARS: usize = 1024;

/// `A-Z a-z 0-9 + / _ -`: the base64 and base64url alphabets.
fn is_base64_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'_' | b'-')
}

/// `value` with every base64 run of [`SESSION_TOOL_BASE64_RUN_MIN_CHARS`]+ characters (and up to two `=` of padding)
/// replaced by a marker, in one linear pass. `Cow::Borrowed` when nothing is dropped.
pub fn drop_base64_runs(value: &str) -> Cow<'_, str> {
    // Runs and padding are ASCII, so they count alike in bytes and UTF-16 units and every cut is on a character.
    let bytes = value.as_bytes();
    let mut parts = String::new();
    let mut kept = 0;
    let mut at = 0;
    while at < bytes.len() {
        let run = bytes[at..].iter().take_while(|byte| is_base64_char(**byte)).count();
        if run < SESSION_TOOL_BASE64_RUN_MIN_CHARS {
            at += run + 1;
            continue;
        }
        let padding = bytes[at + run..].iter().take(2).take_while(|byte| **byte == b'=').count();
        let end = at + run + padding;
        parts.push_str(&value[kept..at]);
        parts.push_str(&format!("[base64 omitted: {} bytes]", base64_bytes(run + padding)));
        kept = end;
        at = end;
    }
    if kept == 0 {
        return Cow::Borrowed(value);
    }
    parts.push_str(&value[kept..]);
    Cow::Owned(parts)
}

/// How deep the walk goes; deeper values are kept as they are.
const PERSIST_WALK_MAX_DEPTH: usize = 12;

/// The call's own arguments, under each provider's key (Claude `input`, Codex `arguments`, Grok
/// `rawInput`/`tool_input`, OpenCode `state.input`): kept as the agent wrote them, like any tool's.
const ARGUMENT_KEYS: [&str; 4] = ["arguments", "input", "rawInput", "tool_input"];

/// Approximate decoded size of base64 text of that many UTF-16 units.
fn base64_bytes(length: usize) -> usize {
    length * 3 / 4
}

/// The string bounded; `None` when it stays as it is.
fn bound_string(value: &str) -> Option<String> {
    if value.starts_with("data:") && rt::str16::len(value) > DATA_URL_KEEP_CHARS {
        let comma = value.find(',');
        let head = comma.map(|comma| &value[5..comma]).filter(|head| rt::str16::len(head) + 5 < 200).unwrap_or("data");
        let body = &value[comma.map_or(0, |comma| comma + 1)..];
        return Some(format!("[{head} omitted: {} bytes]", base64_bytes(rt::str16::len(body))));
    }
    if let Cow::Owned(stripped) = drop_base64_runs(value) {
        return Some(bound_string(&stripped).unwrap_or(stripped));
    }
    if value.len() <= SESSION_TOOL_PERSISTED_STRING_MAX_BYTES {
        return None;
    }
    // Cut on a whole character: a decoder reads a split one at the end as U+FFFD (and drops a leading BOM).
    let decoded = String::from_utf8_lossy(&value.as_bytes()[..SESSION_TOOL_PERSISTED_STRING_MAX_BYTES]);
    let head = decoded.strip_prefix('\u{FEFF}').unwrap_or(&decoded);
    let head = head.strip_suffix('\u{FFFD}').unwrap_or(head);
    let cut = format!("{head}… [{} bytes omitted]", value.len() - head.len());
    (cut != value).then_some(cut)
}

/// `{ ...rest, omittedBytes }` of a record whose `data` is that base64 text.
fn without_data(record: &Map<String, Value>, data: &str) -> Value {
    let mut rest: Map<String, Value> = record.iter().filter(|(key, _)| *key != "data").map(|(key, entry)| (key.clone(), entry.clone())).collect();
    rest.insert("omittedBytes".to_owned(), base64_bytes(rt::str16::len(data)).into());
    Value::Object(rest)
}

/// The value bounded; `None` when it stays as it is.
fn bound_value(value: &Value, depth: usize) -> Option<Value> {
    if let Value::String(text) = value {
        return bound_string(text).map(Value::String);
    }
    if depth > PERSIST_WALK_MAX_DEPTH {
        return None;
    }
    match value {
        Value::Array(entries) => {
            let bounded: Vec<Option<Value>> = entries.iter().map(|entry| bound_value(entry, depth + 1)).collect();
            bounded.iter().any(Option::is_some).then(|| bounded.into_iter().zip(entries).map(|(next, entry)| next.unwrap_or_else(|| entry.clone())).collect())
        }
        Value::Object(record) => {
            // An image content block: MCP/ACP `{type: "image", data, mimeType}`, or Claude's
            // `{type: "image", source: {type: "base64", data, media_type}}`.
            if record.get("type").and_then(Value::as_str) == Some("image") {
                if let Some(data) = record.get("data").and_then(Value::as_str) {
                    return Some(without_data(record, data));
                }
                if let Some(source) = rt::json::record(record.get("source")) {
                    if let Some(data) = source.get("data").and_then(Value::as_str) {
                        let entry = |(key, entry): (&String, &Value)| (key.clone(), if key == "source" { without_data(source, data) } else { entry.clone() });
                        return Some(Value::Object(record.iter().map(entry).collect()));
                    }
                }
            }
            let bounded: Vec<Option<Value>> = record.iter().map(|(key, entry)| if ARGUMENT_KEYS.contains(&key.as_str()) { None } else { bound_value(entry, depth + 1) }).collect();
            bounded.iter().any(Option::is_some).then(|| Value::Object(bounded.into_iter().zip(record).map(|(next, (key, entry))| (key.clone(), next.unwrap_or_else(|| entry.clone()))).collect()))
        }
        _ => None,
    }
}

/// A session tool's row data as the host persists it (`events.ndjson`): the bytes of every image in its result
/// dropped, and any other string past [`SESSION_TOOL_PERSISTED_STRING_MAX_BYTES`] cut. The call's arguments are kept
/// as written. `Cow::Borrowed` when nothing changed.
pub fn bound_session_tool_data(data: &Value) -> Cow<'_, Value> {
    bound_value(data, 0).map_or(Cow::Borrowed(data), Cow::Owned)
}

#[cfg(test)]
#[path = "session_tools_test.rs"]
mod session_tools_test;
