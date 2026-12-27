//! Port of apps/daemon/src/mcp/tools/output.ts
//!
//! Catalog family module `output` (Tool output: `read_tool_output`; unified MCP design 2026-10-15 §4 row 7): a content read,
//! `chat-extras` for chat callers.
use super::session_access::{SessionCardMore, chat_frame, session_among_tabs, session_card, session_claim};
use super::sessions::SESSION_ID_FIELD;
use super::{object_of, row, set, spread};
use orq_api_5::api_pkg::ToolsetId;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    THREAD_ITEM_OUTPUT_MAX_BYTES, ThreadItemOutputResponse, ThreadItemOutputWindowResponse, agent_chat_routes, is_thread_item_output_window,
    stored_command_output, utf8_sequence_length,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions};
use orq_mcp_1::mcp::errors::{ToolError, daemon_error};
use orq_mcp_1::mcp::result::{MAX_ECHO_CHARS, MAX_RESULT_BYTES, clip_text, result_bytes};
use orq_mcp_4::mcp::reads::require_chat_session;
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, Audience, CallContext, OrquesterTool, READ_ONLY, ScopeClaim, ScopeContext, ScopeReads, ScopeSelf, Tier, ToolResultKind, ToolSpec, define_tool,
};
use rt::json::{self, Map, Value};
use rt::{Result, num};
use serde::{Deserialize, Serialize};
use std::rc::Rc;
use zod::z;

/// A window's default size, in UTF-8 bytes of the text.
const DEFAULT_OUTPUT_BYTES: i64 = 40_000;
/// The largest window one call takes: 5 000 under `ok()`'s 60 000-byte cap (`result.rs`), as read_transcript's `maxChars` is.
const MAX_OUTPUT_BYTES: i64 = 55_000;

rt::string_enum! {
    /// What the text is: a command's output, a message's text, or the item's payload.
    enum ToolOutputKind { CommandOutput = "command-output", Message = "message", Payload = "payload" }
}

/// The two things the host's join says about a call's streamed output: the call has not completed (`running`: the text is its output
/// so far), and the join passed the host's cap (`truncated`: the text is its head, [`THREAD_ITEM_OUTPUT_MAX_BYTES`]). `truncated` also
/// marks the part a completion's item kept of a long output ([`stored_command_output`]: Codex's first 64 KiB, the end OpenCode's `bash`
/// tool kept behind its note, the head its generic cut kept before its own). Each `true` or absent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
struct StreamFlags {
    #[serde(skip_serializing_if = "rt::serde_ext::is_false")]
    running: bool,
    #[serde(skip_serializing_if = "rt::serde_ext::is_false")]
    truncated: bool,
}

/// What an item answers: either the whole `text`, which this tool windows itself, or, from a host that windows, the one window of a
/// streamed output the call asked for (always a command's output).
enum ItemOutput {
    Text { kind: ToolOutputKind, text: String, flags: StreamFlags },
    Window { window: ThreadItemOutputWindowResponse, flags: StreamFlags },
}

impl ItemOutput {
    fn text(kind: ToolOutputKind, text: impl Into<String>) -> Self {
        Self::Text { kind, text: text.into(), flags: StreamFlags::default() }
    }
}

/// A call's streamed output as the host answered it: one window, or (a host from before windows) the whole join.
enum StreamedOutput {
    Window(ThreadItemOutputWindowResponse),
    Whole(ThreadItemOutputResponse),
}

/// The window this call reads: UTF-8 bytes of the item's text.
#[derive(Clone, Copy)]
struct ByteWindow {
    /// A whole number of any size: the schema sets no maximum.
    offset: f64,
    max_bytes: i64,
}

/// A thread item as far as this tool reads one: a message with its text, or an activity with its summary.
fn is_thread_item(item: &Value) -> bool {
    match json::get_str(item, &["kind"]) {
        Some("message") => json::get_str(item, &["text"]).is_some(),
        Some("activity") => json::get_str(item, &["summary"]).is_some(),
        _ => false,
    }
}

/// The offset the host is asked for, and the one its window is judged by: it stops one byte past [`THREAD_ITEM_OUTPUT_MAX_BYTES`].
fn sent_offset(offset: f64) -> i64 {
    offset.min((THREAD_ITEM_OUTPUT_MAX_BYTES + 1) as f64) as i64
}

/// The streamed output of the call `item_id` belongs to, as the host joins it from the log
/// (`GET /api/sessions/:id/items/:itemId/output`), or `None` when there is none to read. Asked for as ONE window, this call's
/// `offset` and `max_bytes` (`?offset=&maxBytes=`), which the host cuts from a join it keeps and extends by the log's tail, so a page
/// costs it milliseconds and ships one window, not the whole join. The offset sent stops one byte past
/// [`THREAD_ITEM_OUTPUT_MAX_BYTES`]: no join is longer, so the answer is the same, and a huge offset never goes out as "1e+21". Until
/// its drain-restart after a deploy, a host from before windows ignores the query (its route matches on the path alone) and answers
/// the whole join, which this tool windows itself, as it always did.
///
/// A 404 is never an error: it is the host's own `ITEM_NOT_FOUND`, or a host that predates the route answering its generic route miss
/// (`THREAD_NOT_FOUND` "No route for GET …"), and the item's own text answers instead. Any other failure keeps its code
/// (`daemon_error`); a body that is neither a window nor the whole join is INTERNAL.
async fn streamed_output(api: &dyn DaemonApi, session_id: &str, item_id: &str, window: ByteWindow) -> Result<Option<StreamedOutput>> {
    let query = [("offset".to_owned(), sent_offset(window.offset).to_string()), ("maxBytes".to_owned(), window.max_bytes.to_string())].into();
    let opts = DaemonRequestOptions { query: Some(query), ..Default::default() };
    let res = api.request(DaemonMethod::Get, &agent_chat_routes::item_output(session_id, item_id), opts).await?;
    if res.status == 404 {
        return Ok(None);
    }
    if res.status >= 400 {
        return Err(daemon_error(&res, None).into());
    }
    if is_thread_item_output_window(&res.body) {
        return Ok(Some(StreamedOutput::Window(json::from_value(res.body)?)));
    }
    let body = &res.body;
    let whole = (json::get_str(body, &["output"]), json::get_bool(body, &["complete"]), json::get_bool(body, &["truncated"]));
    let (Some(output), Some(complete), Some(truncated)) = whole else {
        return Err(ToolError::new("INTERNAL", "Expected a tool call's streamed output.").into());
    };
    Ok(Some(StreamedOutput::Whole(ThreadItemOutputResponse { output: output.to_owned(), complete, truncated, ..Default::default() })))
}

/// An item's whole text, as the GUI's "Load full output" viewer reads an item (`readFullOutput` and `fullOutputText`,
/// packages/ui/src/lib/agent-chat/full-output.ts: steps 1, 3 and 4, by one rule, [`stored_command_output`]) and a command's streamed
/// output (step 2, which the viewer reads first for a row whose command streamed). In this order:
///
/// 1. a `command_execution` activity whose own data carries output answers it whole ([`stored_command_output`], from
///    `command_output_text`: the first place, in the preview's reading order, that holds output in the unslimmed item), unless the item
///    is stored cut (`payload.truncated`): an update, persisted already slimmed (§5.6), whose data holds only the preview, or a
///    completion that kept only part of its output (Codex's head past 64 KiB, the end OpenCode's `bash` tool kept behind its "output
///    truncated" note, the head OpenCode's generic cut kept of another command's);
/// 2. else a command's row naming its call (`payload.toolUseId`), a `command_execution` activity or a `tool.output` chunk of
///    `command_output`, answers the call's streamed output, which is in no item's data at all (a Claude background shell's, a running
///    command's so far), joined by the host, when the call streamed any: one window of it from a host that windows (the one this call
///    asked for), else the whole join. Never a file change: Claude streams an Edit's or a Write's result text too (`file_change_output`,
///    "File created successfully at: …"), which is no command's output, and its payload (the edit) is what the GUI's viewer shows;
/// 3. else a completion stored cut answers the part it kept as the command's output, `truncated`, as the GUI's viewer shows it, never as
///    the payload's JSON and never as the whole output (an update's preview never answers here);
/// 4. else a message's text, a string payload as it is, else the payload as indented JSON, else (no payload to write) the row's summary.
async fn item_output(api: &dyn DaemonApi, session_id: &str, item: &Value, window: ByteWindow) -> Result<ItemOutput> {
    let text_of = |key: &str| json::get_str(item, &[key]).unwrap_or_default();
    if text_of("kind") == "message" {
        return Ok(ItemOutput::text(ToolOutputKind::Message, text_of("text")));
    }
    let activity_kind = text_of("activityKind");
    let payload = item.get("payload");
    let field = |key: &str| payload.and_then(|payload| json::get_str(payload, &[key]));
    let stored = stored_command_output(activity_kind, payload.unwrap_or(&Value::Null));
    if let Some(stored) = stored.as_ref().filter(|stored| stored.whole) {
        return Ok(ItemOutput::text(ToolOutputKind::CommandOutput, &stored.text));
    }
    let command = field("itemType") == Some("command_execution") || (activity_kind == "tool.output" && field("streamKind") == Some("command_output"));
    if command && activity_kind.starts_with("tool.") && json::non_empty(field("toolUseId")).is_some() {
        // A call that streamed nothing (an empty join, or a window of one: `totalBytes` 0) has no output to answer.
        match streamed_output(api, session_id, text_of("id"), window).await? {
            Some(StreamedOutput::Window(window)) if window.total_bytes > 0 => {
                let flags = StreamFlags { running: !window.complete, truncated: window.truncated };
                return Ok(ItemOutput::Window { window, flags });
            }
            Some(StreamedOutput::Whole(whole)) if !whole.output.is_empty() => {
                let flags = StreamFlags { running: !whole.complete, truncated: whole.truncated };
                return Ok(ItemOutput::Text { kind: ToolOutputKind::CommandOutput, text: whole.output, flags });
            }
            _ => {}
        }
    }
    // What a completion stored cut kept of a long output (Codex's head, an OpenCode cut's end or head), as printed: only part of it.
    if let Some(stored) = stored {
        let flags = StreamFlags { truncated: true, ..Default::default() };
        return Ok(ItemOutput::Text { kind: ToolOutputKind::CommandOutput, text: stored.text, flags });
    }
    let text = match payload {
        Some(Value::String(text)) => Some(text.clone()),
        payload => payload.and_then(|payload| json::try_stringify(payload, "  ").ok()),
    };
    Ok(ItemOutput::text(ToolOutputKind::Payload, text.unwrap_or_else(|| text_of("summary").to_owned())))
}

/// One ASCII byte's size once `JSON.stringify` has escaped it: `\"`, `\\` and `\b \t \n \f \r` take 2, any other control byte 6
/// (`\u00XX`).
const fn ascii_json_bytes(byte: u8) -> i64 {
    match byte {
        0x22 | 0x5c | 0x08 | 0x09 | 0x0a | 0x0c | 0x0d => 2,
        0x20.. => 1,
        _ => 6,
    }
}

/// A caller's offset past the end of the text: refused, naming the text's size.
fn past_the_end(offset: f64, total_bytes: i64) -> ToolError {
    let offset = num::to_string(offset);
    ToolError::new(
        "INVALID_ARGUMENT",
        format!("offset {offset} is past the end: this output is {total_bytes} bytes (totalBytes). Start at 0, or at the last result's nextOffset."),
    )
}

/// Where the character holding byte `offset` starts: `offset` itself, unless that is a continuation byte (10xxxxxx).
fn character_start(bytes: &[u8], offset: usize) -> usize {
    let mut start = offset;
    // A character's lead byte is at most 3 bytes before any of its continuation bytes.
    while start > 0 && offset - start < 3 && bytes.get(start).is_some_and(|byte| byte & 0xc0 == 0x80) {
        start -= 1;
    }
    start
}

/// Where the window from `start` (a character boundary) ends: after the most whole characters that fit in `max_bytes` bytes and whose
/// JSON text (escaped as `ok()` writes it) fits in `room` bytes. The first character is taken whatever its size (up to 4 bytes, or 6
/// escaped), so a window narrower than it still advances. Linear: each character is costed once.
fn window_end(bytes: &[u8], start: usize, max_bytes: i64, room: i64) -> usize {
    let mut end = start;
    let mut json = 0;
    while let Some(&lead) = bytes.get(end) {
        let size = utf8_sequence_length(lead).min(bytes.len() - end);
        // A character past ASCII is written as it is: JSON.stringify escapes only lone surrogates, and UTF-8 has none.
        let cost = if lead < 0x80 { ascii_json_bytes(lead) } else { size as i64 };
        if end > start && ((end + size - start) as i64 > max_bytes || json + cost > room) {
            break;
        }
        end += size;
        json += cost;
    }
    end
}

/// A page's answer; `next_offset` absent on the last one.
fn page(item_id: &str, kind: ToolOutputKind, text: &str, offset: i64, total_bytes: i64, next_offset: Option<i64>, flags: StreamFlags) -> Map<String, Value> {
    let mut page = Map::new();
    set(&mut page, "itemId", item_id);
    set(&mut page, "kind", kind);
    set(&mut page, "text", text);
    set(&mut page, "offset", offset);
    set(&mut page, "totalBytes", total_bytes);
    if let Some(next_offset) = next_offset {
        set(&mut page, "nextOffset", next_offset);
    }
    spread(&mut page, object_of(&flags));
    page
}

/// The page a host's window answers: the window trimmed, by the rule the whole text is windowed with ([`window_end`]), to the result's
/// room, so a page is the same bytes, offsets and flags whichever host cut it, and whichever cut the page before it. Trusted only within
/// what the host's own rules allow (`utf8_window`, `agent_host/store/tool_output.rs`): no longer than any join; starting at the offset
/// asked for, or at most 3 bytes before it (the lead byte of the character it falls in); at most `max_bytes`, or one whole character, up
/// to 4 bytes; inside the join; and empty only at its end. Anything else is INTERNAL, never a page.
fn window_page(item_id: &str, asked: ByteWindow, window: &ThreadItemOutputWindowResponse, flags: StreamFlags, budget: i64) -> Result<Map<String, Value>> {
    let kind = ToolOutputKind::CommandOutput;
    let ThreadItemOutputWindowResponse { offset, total_bytes, ref text, .. } = *window;
    let requested = sent_offset(asked.offset).min(total_bytes);
    let length = text.len() as i64;
    let sane = total_bytes <= THREAD_ITEM_OUTPUT_MAX_BYTES as i64
        && offset <= requested
        && offset >= requested - 3
        && length <= asked.max_bytes.max(4)
        && offset + length <= total_bytes
        && (length > 0 || offset == total_bytes);
    if !sane {
        return Err(ToolError::new("INTERNAL", "Expected a window of a tool call's streamed output.").into());
    }
    if asked.offset > total_bytes as f64 {
        return Err(past_the_end(asked.offset, total_bytes).into());
    }
    let frame = result_bytes(&page(item_id, kind, "", offset, total_bytes, Some(total_bytes), flags));
    let kept = window_end(text.as_bytes(), 0, asked.max_bytes, budget - frame);
    let end = offset + kept as i64;
    Ok(page(item_id, kind, text.get(..kept).unwrap_or_default(), offset, total_bytes, (end < total_bytes).then_some(end), flags))
}

/// A tool row's output window within `budget` bytes of result (the pre-catalog read_tool_output's answer at the full cap).
async fn tool_output(api: &dyn DaemonApi, args: &OutputArgs, budget: i64) -> Result<Map<String, Value>> {
    let asked = ByteWindow { offset: args.offset, max_bytes: args.max_bytes };
    require_chat_session(api, &args.session_id).await?;
    // The unslimmed item (§5.6), the GUI's "Load full output" read: `GET /api/sessions/:id/items/:itemId`.
    let res = api.request(DaemonMethod::Get, &agent_chat_routes::item(&args.session_id, &args.item_id), DaemonRequestOptions::default()).await?;
    if res.status == 404 {
        let id = clip_text(&args.item_id, MAX_ECHO_CHARS);
        return Err(ToolError::new(
            "NOT_FOUND",
            format!("No item \"{id}\" in this session: it is gone, or it never existed. Item ids come from read_transcript — a tool row's outputItemId."),
        )
        .into());
    }
    if res.status >= 400 {
        return Err(daemon_error(&res, None).into());
    }
    let Some(item) = res.body.get("item").filter(|item| is_thread_item(item)) else {
        return Err(ToolError::new("INTERNAL", "Expected a thread item.").into());
    };
    let (kind, text, flags) = match item_output(api, &args.session_id, item, asked).await? {
        ItemOutput::Window { window, flags } => return window_page(&args.item_id, asked, &window, flags, budget),
        ItemOutput::Text { kind, text, flags } => (kind, text, flags),
    };
    // The text's UTF-8, which every offset counts in.
    let bytes = text.as_bytes();
    let total_bytes = bytes.len() as i64;
    if asked.offset > total_bytes as f64 {
        return Err(past_the_end(asked.offset, total_bytes).into());
    }
    let start = character_start(bytes, asked.offset as usize);
    // The text's room: the cap less the answer around it, with nextOffset at its widest (it never passes totalBytes).
    let frame = result_bytes(&page(&args.item_id, kind, "", start as i64, total_bytes, Some(total_bytes), flags));
    let end = window_end(bytes, start, asked.max_bytes, budget - frame);
    let next = (end < bytes.len()).then_some(end as i64);
    Ok(page(&args.item_id, kind, text.get(start..end).unwrap_or_default(), start as i64, total_bytes, next, flags))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OutputArgs {
    session_id: String,
    item_id: String,
    offset: f64,
    #[serde(with = "rt::serde_ext::int")]
    max_bytes: i64,
}

async fn run_read_tool_output(args: OutputArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    if ctx.caller.is_external() {
        return tool_output(api, &args, MAX_RESULT_BYTES).await;
    }
    let tabs = session_among_tabs(api, &args.session_id).await?;
    let frame = chat_frame(&ctx.caller, &tabs.sessions, &tabs.summary);
    let mut result = frame.before;
    spread(&mut result, tool_output(api, &args, MAX_RESULT_BYTES - frame.bytes).await?);
    spread(&mut result, frame.after);
    Ok(result)
}

fn read_tool_output() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "read_tool_output".into(),
        title: "Read a tool's full output".into(),
        description: "A tool call's whole output. kind: command-output (so far if running; partial if truncated), message or payload (JSON). Read in UTF-8 byte windows: while nextOffset is present, call again with offset = nextOffset.".into(),
        input: z::shape([
            ("sessionId", SESSION_ID_FIELD.clone()),
            ("itemId", z::string().min(1).describe("A tool row's outputItemId from read_transcript.")),
            ("offset", z::number().int().min(0).default(0)),
            ("maxBytes", z::number().int().min(1).max(MAX_OUTPUT_BYTES).default(DEFAULT_OUTPUT_BYTES).describe("Fewer when one result cannot hold them.")),
        ]),
        audiences: vec![Audience::External, Audience::Chat],
        toolset: ToolsetId::ChatExtras,
        tier: Tier::Read.into(),
        annotations: READ_ONLY,
        result_kind: ToolResultKind::Json,
    };
    let scope = async |args: OutputArgs, ctx: ScopeContext| {
        session_claim(&ctx, &args.session_id, ScopeClaim { reads: ScopeReads::Content, self_: Some(ScopeSelf::Allow), ..Default::default() }).await
    };
    define_tool(OrquesterTool::new(spec, scope, run_read_tool_output).with_approval(async |args: OutputArgs, ctx| {
        session_card(&ctx, &args.session_id, "read a tool's output in", vec![row("Item", args.item_id)], SessionCardMore::default()).await
    }))
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([read_tool_output()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn output_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
