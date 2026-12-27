//! Port of apps/daemon/src/mcp/tools/output.test.ts
//!
//! The `read_tool_output` tool, read over a host that windows with this crate's `tool_output_window` as well as one that answers the whole join.
use crate::agent_host::store::tool_output::tool_output_window;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    THREAD_ITEM_OUTPUT_MAX_BYTES, ThreadActivityItem, ThreadActivityTone, ThreadItemOutputResponse, ThreadItemOutputWindowQuery,
    ThreadMessageRole, agent_chat_routes, slim_activity_payload,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonResponse};
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_1::mcp::result::{ok, result_bytes};
use orq_mcp_3::mcp::fixtures::{activity, chat_summary, message, shell_summary};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::{AnyOrquesterTool, CallContext, CallTurn, ScopeContext, ToolCaller};
use orq_mcp_tools_3::mcp::tools::output::output_family;
use rt::abort::AbortController;
use rt::json::{self, Map, Value};
use serde_json::json;
use std::rc::Rc;
use zod::z;

type Page = Map<String, Value>;

fn tool() -> AnyOrquesterTool {
    output_family().iter().find(|tool| tool.name == "read_tool_output").unwrap().clone()
}
/// The arguments as `run()` receives them: parsed by the tool's own schema, strict, defaults applied (the executor).
fn parse(args: &Value) -> Result<Page, String> {
    let parsed = z::object(tool().input.clone()).strict().parse(args).map_err(|error| error.to_string())?;
    Ok(parsed.as_object().unwrap().clone())
}
/// An external caller's context (full trust), as the executor builds it for `/mcp`.
fn ctx(api: &Rc<FakeDaemonApi>) -> CallContext {
    let scope = ScopeContext { api: api.clone(), signal: AbortController::new().signal(), now: Rc::new(|| 0), caller: ToolCaller::External };
    CallContext::new(scope, CallTurn::external())
}
fn reply(status: i64, body: Value) -> DaemonResponse {
    DaemonResponse { status, body }
}
/// A `[status, { error: { code, message } }]` answer.
fn refused(status: i64, code: &str, message: &str) -> DaemonResponse {
    reply(status, json!({ "error": { "code": code, "message": message } }))
}
fn id_of(item: &Value) -> &str {
    item["id"].as_str().unwrap()
}
/// A daemon whose chat session c1 holds `item` whole (the unslimmed read, §5.6), beside a terminal tab t1.
fn holding(item: &Value) -> Rc<FakeDaemonApi> {
    FakeDaemonApi::new()
        .on(DaemonMethod::Get, "/api/sessions", reply(200, json!([chat_summary(), shell_summary()])))
        .on(DaemonMethod::Get, &agent_chat_routes::item("c1", id_of(item)), reply(200, json!({ "item": item })))
}
async fn try_read(api: &Rc<FakeDaemonApi>, args: Value) -> rt::Result<Page> {
    let mut call = json!({ "sessionId": "c1" });
    json::spread(call.as_object_mut().unwrap(), &args);
    let answer = tool().run(parse(&call).unwrap(), ctx(api)).await?;
    Ok(answer.as_object().unwrap().clone())
}
async fn read(api: &Rc<FakeDaemonApi>, args: Value) -> Page {
    try_read(api, args).await.unwrap()
}
async fn read_item(api: &Rc<FakeDaemonApi>, item: &Value) -> Page {
    read(api, json!({ "itemId": id_of(item) })).await
}
async fn refusal(api: &Rc<FakeDaemonApi>, args: Value) -> ToolError {
    try_read(api, args).await.unwrap_err().downcast_ref::<ToolError>().unwrap().clone()
}
fn text_of(page: &Page) -> &str {
    page["text"].as_str().unwrap()
}
fn kind_and_text(page: &Page) -> (&str, &str) {
    (page["kind"].as_str().unwrap(), text_of(page))
}
fn pretty(value: &Value) -> String {
    json::stringify_pretty(value, 2)
}
/// `toBe(page)` of `ok(page).structuredContent`: never `ok()`'s last-resort cut.
fn assert_uncut(page: &Page) {
    assert_eq!(ok(page.clone()).structured_content.as_ref(), Some(page));
}
fn tool_row(activity_kind: &str, summary: &str, payload: Value) -> Value {
    json::to_value(&ThreadActivityItem { tone: ThreadActivityTone::Tool, summary: summary.to_owned(), ..activity(activity_kind, payload) })
}
/// A command row as its provider wrote it: a `command_execution` completion carrying `data`.
fn command_row(data: Value) -> Value {
    let payload = json!({ "itemType": "command_execution", "toolUseId": "call-1", "title": "Run it", "status": "completed", "data": data });
    tool_row("tool.completed", "Run it", payload)
}
/// The same, its payload marked `truncated`.
fn cut_row(data: Value) -> Value {
    let mut row = command_row(data);
    row["payload"]["truncated"] = json!(true);
    row
}
fn call_row(activity_kind: &str, status: &str, data: Value) -> Value {
    let payload = json!({ "itemType": "command_execution", "toolUseId": "call-1", "title": "pnpm test", "status": status, "data": data });
    tool_row(activity_kind, "pnpm test", payload)
}
fn lines(count: usize, line: impl Fn(usize) -> String) -> String {
    (0..count).map(|i| line(i) + "\n").collect()
}
/// Terminal output with ANSI colours: an ESC is six bytes once JSON-escaped, a quote or a backslash two, a newline two.
fn escape_heavy(count: usize) -> String {
    lines(count, |i| format!("\u{1b}[32m✓\u{1b}[0m \"case {i}\" C:\\tmp\\{i}"))
}
/// Control characters alone: six bytes each once escaped.
fn control_characters() -> String {
    (0..30_000u32).map(|i| char::from_u32(1 + i % 7).unwrap()).collect()
}

/// Page through an item the way a caller is told to: from `nextOffset` until there is none.
async fn read_all(api: &Rc<FakeDaemonApi>, item_id: &str, max_bytes: Option<i64>) -> (String, Vec<Page>) {
    let (mut pages, mut text, mut offset) = (Vec::<Page>::new(), String::new(), 0);
    loop {
        let mut args = json!({ "itemId": item_id, "offset": offset });
        if let Some(max_bytes) = max_bytes {
            args["maxBytes"] = json!(max_bytes);
        }
        let page = read(api, args).await;
        assert!(result_bytes(&page) <= 60_000, "page {} is {} bytes", pages.len() + 1, result_bytes(&page));
        assert_eq!(page["offset"], offset, "every page starts where the last one ended");
        text.push_str(text_of(&page));
        let next = page.get("nextOffset").map(|next| next.as_i64().unwrap());
        let read_bytes = text_of(&page).len() as i64;
        pages.push(page);
        let Some(next) = next else { return (text, pages) };
        assert_eq!(next, offset + read_bytes, "nextOffset is offset + the page's UTF-8 bytes");
        assert!(next > offset, "every page advances");
        offset = next;
    }
}

/// read_tool_output validates byte-window bounds and applies documented defaults
#[test]
fn validates_bounds_and_applies_defaults() {
    let args = |over: Value| {
        let mut args = json!({ "sessionId": "c1", "itemId": "i1" });
        json::spread(args.as_object_mut().unwrap(), &over);
        args
    };
    let defaults = parse(&args(json!({}))).unwrap();
    assert_eq!((&defaults["offset"], &defaults["maxBytes"]), (&json!(0), &json!(40_000)));
    assert!(parse(&args(json!({ "maxBytes": 0 }))).unwrap_err().contains("greater than or equal to 1"));
    assert!(parse(&args(json!({ "maxBytes": 55_001 }))).unwrap_err().contains("less than or equal to 55000"));
    assert!(parse(&args(json!({ "offset": -1 }))).is_err());
    assert!(parse(&args(json!({ "itemId": "" }))).is_err());
}

/// a message answers its text, and any other item the GUI viewer's text: a string payload as it is, else indented JSON, else the summary
#[rt::test]
async fn answers_the_gui_viewers_text() {
    let message = message(ThreadMessageRole::Assistant, &format!("Done.\n\n{}", "The migration ran. ".repeat(2_000)));
    let reply = json::to_value(&message);
    let expected = json!({ "itemId": message.id, "kind": "message", "text": message.text, "offset": 0, "totalBytes": message.text.len() });
    assert_eq!(Value::Object(read_item(&holding(&reply), &reply).await), expected);
    // An MCP tool call: no command output to read, so its payload whole, as the GUI's viewer shows it.
    let result = json!({ "content": [{ "type": "text", "text": "found" }] });
    let payload =
        json!({ "itemType": "mcp_tool_call", "toolUseId": "m1", "title": "search", "data": { "item": { "tool": "search", "result": result } } });
    let mcp_call = tool_row("tool.completed", "tool.completed", payload.clone());
    let text = pretty(&payload);
    let expected = json!({ "itemId": id_of(&mcp_call), "kind": "payload", "text": text, "offset": 0, "totalBytes": text.len() });
    assert_eq!(Value::Object(read_item(&holding(&mcp_call), &mcp_call).await), expected);
    // A command whose data carries no output in any place the preview reads (Claude's block-array tool_result), and that streamed none (this
    // daemon answers the join 404), is a payload too.
    let result = json!({ "type": "tool_result", "content": [{ "type": "text", "text": "a.ts" }] });
    let blocks = command_row(json!({ "toolName": "Bash", "input": { "command": "ls" }, "result": result }));
    assert_eq!(kind_and_text(&read_item(&holding(&blocks), &blocks).await), ("payload", pretty(&blocks["payload"]).as_str()));
    let text = json::to_value(&activity("runtime.warning", json!("a plain string payload\n")));
    assert_eq!(kind_and_text(&read_item(&holding(&text), &text).await), ("payload", "a plain string payload\n"));
    let mut bare = json::to_value(&activity("session.identity-changed", Value::Null));
    bare.as_object_mut().unwrap().remove("payload");
    bare["summary"] = json!("Switched to the work account");
    assert_eq!(kind_and_text(&read_item(&holding(&bare), &bare).await), ("payload", "Switched to the work account"));
}

/// windows are UTF-8 byte windows that never split a character, and chain through nextOffset to the end
#[rt::test]
async fn windows_never_split_a_character() {
    // 4-, 3-, 2- and 1-byte characters, so almost every window edge falls inside one.
    let output = "😀語é!\n".repeat(8);
    let row = command_row(json!({ "item": { "command": "yes", "aggregatedOutput": output } }));
    let (api, id) = (holding(&row), id_of(&row));
    for max_bytes in [1, 2, 3, 5, 7, 100, 1_001] {
        let (text, pages) = read_all(&api, id, Some(max_bytes)).await;
        assert_eq!(text, output, "maxBytes {max_bytes}: byte-exact");
        for page in &pages {
            let text = text_of(page);
            assert!(!text.contains('\u{fffd}'), "no character was split");
            assert_eq!(page["totalBytes"], output.len());
            // A window holds at most maxBytes, unless maxBytes is narrower than the one character it starts with.
            assert!(text.len() as i64 <= max_bytes || text.chars().count() == 1, "maxBytes {max_bytes}: a {}-byte page", text.len());
        }
    }
    // The default window, over a longer output: at most 40 000 bytes, ended on a character boundary.
    let long = command_row(json!({ "item": { "command": "yes", "aggregatedOutput": "😀語é!\n".repeat(5_000) } }));
    let first = read_item(&holding(&long), &long).await;
    assert_eq!(first["totalBytes"], 55_000);
    let next = first["nextOffset"].as_i64().unwrap();
    assert!(next <= 40_000 && next > 40_000 - 4, "nextOffset {next}");
    assert_eq!(text_of(&first).len() as i64, next);
    // A maxBytes narrower than the character at offset takes that character whole, so paging always advances.
    let narrow = read(&api, json!({ "itemId": id, "maxBytes": 1 })).await;
    assert_eq!((text_of(&narrow), &narrow["nextOffset"]), ("😀", &json!(4)));
    // An offset inside a character starts at that character: `offset` says where the text begins.
    let inside = read(&api, json!({ "itemId": id, "offset": 5, "maxBytes": 5 })).await;
    assert_eq!((&inside["offset"], text_of(&inside), &inside["nextOffset"]), (&json!(4), "語é", &json!(9)));
}

/// an offset at the end reads nothing more; one past it is refused, naming totalBytes
#[rt::test]
async fn offset_past_the_end_is_refused() {
    let row = command_row(json!({ "item": { "command": "echo hi", "aggregatedOutput": "hi\n" } }));
    let (api, id) = (holding(&row), id_of(&row));
    let expected = json!({ "itemId": id, "kind": "command-output", "text": "", "offset": 3, "totalBytes": 3 });
    assert_eq!(Value::Object(read(&api, json!({ "itemId": id, "offset": 3 })).await), expected);
    let error = refusal(&api, json!({ "itemId": id, "offset": 4 })).await;
    assert_eq!(error.code, "INVALID_ARGUMENT");
    assert!(error.message.contains("offset 4 is past the end"), "{}", error.message);
    assert!(error.message.contains("3 bytes (totalBytes)"), "{}", error.message);
}

/// every answer stays within the result cap: an escape-heavy window at the largest maxBytes comes back shorter
#[rt::test]
async fn answers_stay_within_the_result_cap() {
    let output = escape_heavy(6_000);
    let row = command_row(json!({ "item": { "command": "pnpm test --color", "aggregatedOutput": output } }));
    let (api, id) = (holding(&row), id_of(&row));
    let first = read(&api, json!({ "itemId": id, "maxBytes": 55_000 })).await;
    assert!(result_bytes(&first) <= 60_000, "{} bytes", result_bytes(&first));
    assert!(first["nextOffset"].as_i64().unwrap() < 55_000, "the window was shortened");
    assert_uncut(&first);
    assert_eq!(read_all(&api, id, Some(55_000)).await.0, output);
    // Control characters alone (six bytes each once escaped) and CJK (three bytes each, unescaped).
    for text in [control_characters(), "語".repeat(30_000)] {
        let other = command_row(json!({ "item": { "command": "cat", "aggregatedOutput": text } }));
        let (api, id) = (holding(&other), id_of(&other));
        let page = read(&api, json!({ "itemId": id, "maxBytes": 55_000 })).await;
        assert!(result_bytes(&page) <= 60_000, "{} bytes", result_bytes(&page));
        assert_eq!(read_all(&api, id, Some(55_000)).await.0, text);
    }
}

/// an item the host does not have is NOT_FOUND, saying where item ids come from; any other failure keeps its code
#[rt::test]
async fn missing_item_is_not_found() {
    let route = |id: &str| agent_chat_routes::item("c1", id);
    let restarting = "The agent host is restarting. Retry the same commandId.";
    let api = FakeDaemonApi::new()
        .on(DaemonMethod::Get, "/api/sessions", reply(200, json!([chat_summary()])))
        .on(DaemonMethod::Get, &route("gone"), refused(404, "THREAD_NOT_FOUND", "No item 'gone'."))
        .on(DaemonMethod::Get, &route("busy"), refused(503, "HOST_UNAVAILABLE", restarting))
        .on(DaemonMethod::Get, &route("odd"), reply(200, json!({ "nothing": true })));
    let gone = refusal(&api, json!({ "itemId": "gone" })).await;
    assert_eq!(gone.code, "NOT_FOUND");
    assert!(gone.message.contains("read_transcript") && gone.message.contains("outputItemId"), "{}", gone.message);
    assert_eq!(refusal(&api, json!({ "itemId": "busy" })).await.code, "HOST_UNAVAILABLE");
    assert_eq!(refusal(&api, json!({ "itemId": "odd" })).await.code, "INTERNAL");
    // A caller's long id is quoted back cut.
    let long = refusal(&api, json!({ "itemId": "x".repeat(5_000) })).await;
    assert_eq!(long.code, "NOT_FOUND");
    assert!(rt::str16::len(&long.message) < 300);
}

fn asked(api: &Rc<FakeDaemonApi>, test: impl Fn(&str) -> bool) -> bool {
    api.calls.borrow().iter().any(|call| test(&call.path))
}

/// only a chat session's items are read: an unknown session and a terminal tab are refused before any item read
#[rt::test]
async fn only_chat_sessions_items_are_read() {
    let row = command_row(json!({ "item": { "aggregatedOutput": "x" } }));
    let api = holding(&row);
    assert_eq!(refusal(&api, json!({ "sessionId": "nope", "itemId": id_of(&row) })).await.code, "SESSION_NOT_FOUND");
    assert_eq!(refusal(&api, json!({ "sessionId": "t1", "itemId": id_of(&row) })).await.code, "NOT_A_CHAT_SESSION");
    assert!(!asked(&api, |path| path.contains("/items/")), "no item was read");
    // An id is a path segment: it goes out encoded, as `agent_chat_routes` builds it.
    let payload = json!({ "itemType": "command_execution", "toolUseId": "bg", "data": { "item": { "aggregatedOutput": "tail\n" } } });
    let mut shell = json::to_value(&activity("tool.completed", payload));
    shell["id"] = json!("bgshell:task-1/2");
    assert_eq!(text_of(&read_item(&holding(&shell), &shell).await), "tail\n");
}

// --- streamed output: the chunks the host joins (`GET …/items/:itemId/output`) ---

/// The two hosts a daemon may be talking to during a deploy: every answer below is the same from either.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Host {
    /// Answers the join WHOLE, whatever window the query asks for: a host from before windows (it has the route, and matches it on the path
    /// alone), which is what answers until its drain-restart after a deploy. read_tool_output windows such a body itself.
    IgnoresTheWindow,
    /// A join comes back one window at a time, cut by the host's storage rules ([`tool_output_window`]); any other answer (a 404, a 503, a
    /// broken body) as it is.
    Windows,
}
const HOSTS: [Host; 2] = [Host::IgnoresTheWindow, Host::Windows];
impl Host {
    /// A daemon whose session c1 holds `item`, and whose host answers the join of its call's streamed output as `joined` says.
    fn answering(self, item: &Value, joined: DaemonResponse) -> Rc<FakeDaemonApi> {
        let route = agent_chat_routes::item_output("c1", id_of(item));
        if self == Self::IgnoresTheWindow {
            return holding(item).on(DaemonMethod::Get, &route, joined);
        }
        holding(item).on_fn(DaemonMethod::Get, &route, move |call| {
            if joined.status != 200 || !joined.body["output"].is_string() {
                return Ok(joined.clone());
            }
            // The MCP schema supplies valid numeric window values; HTTP parsing has its own route tests.
            let asked = |key: &str| call.query.as_ref().unwrap()[key].parse::<i64>().unwrap();
            let window = ThreadItemOutputWindowQuery { offset: Some(asked("offset")), max_bytes: Some(asked("maxBytes")) };
            let body: ThreadItemOutputResponse = json::from_value(joined.body.clone())?;
            Ok(reply(200, json::to_value(&tool_output_window(&body, window))))
        })
    }
}

/// A whole join of `tool_use_id`'s output.
fn joined(tool_use_id: &str, output: &str, complete: bool) -> DaemonResponse {
    reply(200, json!({ "toolUseId": tool_use_id, "output": output, "complete": complete, "truncated": false }))
}
const SHELL_OUTPUT: &str = "make: entering\n  [100%] linked\n";

/// A background shell's completion as ingestion stores it: whole, and holding no output: the CLI streamed it.
fn shell_done() -> Value {
    let data = json!({ "toolName": "Bash", "input": { "command": "make -j8" }, "background": true, "exitCode": 0 });
    let payload = json!({
        "itemType": "command_execution", "toolUseId": "bgshell:task-1", "title": "Background shell", "status": "completed", "agentId": "task-1",
        "data": data,
    });
    let mut row = tool_row("tool.completed", "Background shell", payload);
    row["agentId"] = json!("task-1");
    row
}

/// the item's own unslimmed output takes precedence over the streamed copy
#[rt::test]
async fn own_output_takes_precedence() {
    let output = lines(100, |i| format!("ok {i}"));
    let row = call_row("tool.completed", "completed", json!({ "item": { "command": "pnpm test", "aggregatedOutput": output } }));
    let api = Host::IgnoresTheWindow.answering(&row, joined("call-1", "the streamed copy", true));
    let page = read_item(&api, &row).await;
    assert_eq!(kind_and_text(&page), ("command-output", output.as_str()));
    assert!(!page.contains_key("running"));
    assert!(!asked(&api, |path| path.ends_with("/output")), "the join was never read");
}

/// ${host}: a running call answers its output so far with running: true, and says truncated when the host's cap cut it
#[rt::test]
async fn running_call_answers_its_output_so_far() {
    for host in HOSTS {
        let started = call_row("tool.started", "inProgress", json!({ "item": { "command": "pnpm test", "aggregatedOutput": null } }));
        let so_far = read_item(&host.answering(&started, joined("call-1", "test 0 passed\n", false)), &started).await;
        let expected = json!({
            "itemId": id_of(&started), "kind": "command-output", "text": "test 0 passed\n", "offset": 0, "totalBytes": 14, "running": true,
        });
        assert_eq!(Value::Object(so_far), expected, "{host:?}");
        // Cut by the host's cap, and escape-heavy (ANSI colours): every page still fits the result cap, flags and all.
        let long = escape_heavy(6_000);
        let mut answer = joined("call-1", &long, false);
        answer.body["truncated"] = json!(true);
        let (text, pages) = read_all(&host.answering(&started, answer), id_of(&started), Some(55_000)).await;
        assert_eq!(text, long, "{host:?}");
        for page in &pages {
            assert_eq!((&page["kind"], &page["running"], &page["truncated"]), (&json!("command-output"), &json!(true), &json!(true)), "{host:?}");
            assert!(result_bytes(page) <= 60_000, "{} bytes", result_bytes(page));
        }
    }
}

/// ${host}: a stored-slimmed update is never command-output: its data is the preview — the join answers, else its payload
#[rt::test]
async fn slimmed_update_is_never_command_output() {
    for host in HOSTS {
        let output = lines(50, |i| format!("test {i} passed"));
        let live = call_row("tool.updated", "inProgress", json!({ "item": { "command": "pnpm test", "aggregatedOutput": output } }));
        // As ingestion persists it (§5.6) and `GET …/items/:itemId` serves it back: cut, `truncated` and all.
        let mut stored = live.clone();
        stored["payload"] = slim_activity_payload(&live["payload"]).into_owned();
        let page = read_item(&host.answering(&stored, joined("call-1", &output, false)), &stored).await;
        assert_eq!(kind_and_text(&page), ("command-output", output.as_str()), "{host:?}");
        assert_eq!(page["running"], true, "{host:?}");
        // Nothing streamed (an empty join, or an empty window of one, totalBytes 0): the payload as it is stored, never its one-line preview
        // labelled as the output.
        let none = read_item(&host.answering(&stored, joined("call-1", "", false)), &stored).await;
        assert_eq!(kind_and_text(&none), ("payload", pretty(&stored["payload"]).as_str()), "{host:?}");
    }
}

/// ${host}: a completion that kept only its output's head reads the call's join — never the head as the whole output
#[rt::test]
async fn kept_head_reads_the_join() {
    for host in HOSTS {
        // As the Codex adapter stores a command whose output passed 64 KiB: the head in `data.item.aggregatedOutput`, the payload marked
        // `truncated`.
        let whole = lines(400, |i| format!("ok {i}"));
        let cut = cut_row(json!({ "command": "pnpm test", "cwd": "/w/p", "item": { "aggregatedOutput": whole[..600] } }));
        let (text, pages) = read_all(&host.answering(&cut, joined("call-1", &whole, true)), id_of(&cut), None).await;
        assert_eq!(text, whole, "{host:?}");
        for page in &pages {
            assert_eq!((&page["kind"], page.contains_key("truncated")), (&json!("command-output"), false), "{host:?}");
        }
    }
}

/// A kept part answers as command-output, `truncated`.
fn kept_part(item: &Value, text: &str) -> Value {
    json!({ "itemId": id_of(item), "kind": "command-output", "text": text, "offset": 0, "totalBytes": text.len(), "truncated": true })
}
/// A host from before the route answers its route miss.
fn route_miss(item: &Value) -> DaemonResponse {
    refused(404, "THREAD_NOT_FOUND", &format!("No route for GET /threads/c1/items/{}/output.", id_of(item)))
}

/// ${host}: with no join to give — nothing streamed, or no route — a completion's kept head answers as command-output, truncated
#[rt::test]
async fn kept_head_answers_truncated_without_a_join() {
    for host in HOSTS {
        let head = lines(60, |i| format!("ok {i}"));
        let cut = cut_row(json!({ "command": "pnpm test", "cwd": "/w/p", "item": { "aggregatedOutput": head } }));
        // Nothing streamed: an empty join, or an empty window of one (totalBytes 0).
        let empty = read_item(&host.answering(&cut, joined("call-1", "", true)), &cut).await;
        assert_eq!(Value::Object(empty), kept_part(&cut, &head), "{host:?}");
        // A host from before the route answers its route miss; the host's own 404 says the item names no call it joined.
        let missed = read_item(&host.answering(&cut, route_miss(&cut)), &cut).await;
        assert_eq!(Value::Object(missed), kept_part(&cut, &head), "{host:?}");
    }
}

/// ${host}: an OpenCode completion whose output the tool cut reads the join; with none, the part it kept — its END — answers, truncated
#[rt::test]
async fn open_code_cut_completion_reads_the_join() {
    for host in HOSTS {
        // As the OpenCode adapter stores a `bash` completion 1.18.32's ShellTool cut past its limits: its final output in `data.result` (the note
        // naming the saved file, then the LAST lines, never the first) and the payload marked.
        let whole = lines(400, |i| format!("line {i}"));
        let end = &whole[whole.len() - 600..];
        let kept = format!("...output truncated...\n\nFull output saved to: /home/u/.local/share/opencode/tool-output/tool_1\n\n{end}");
        let data = |result: &str| {
            json!({ "tool": "bash", "toolUseId": "call-1", "state": { "status": "completed" }, "command": "seq 0 399", "result": result })
        };
        let cut = cut_row(data(&kept));
        let (text, _) = read_all(&host.answering(&cut, joined("call-1", &whole, true)), id_of(&cut), None).await;
        assert_eq!(text, whole, "every line the command printed, from the join");
        let empty = read_item(&host.answering(&cut, joined("call-1", "", true)), &cut).await;
        assert_eq!(Value::Object(empty), kept_part(&cut, &kept), "{host:?}");
        // Uncut, the same completion's output is whole: step 1 answers it, and the join is never asked.
        let intact = command_row(data(&whole));
        let api = host.answering(&intact, joined("call-1", "the streamed copy", true));
        let expected = json!({ "itemId": id_of(&intact), "kind": "command-output", "text": whole, "offset": 0, "totalBytes": whole.len() });
        assert_eq!(Value::Object(read_item(&api, &intact).await), expected, "{host:?}");
        assert!(!asked(&api, |path| path.ends_with("/output")), "the join was never read");
    }
}

/// ${host}: a host without the join — an older one's route miss, or its own 404 — falls back to the item's text, never an error
#[rt::test]
async fn host_without_the_join_falls_back() {
    for host in HOSTS {
        let row = shell_done();
        let payload_text = pretty(&row["payload"]);
        // Until its drain-restart after a deploy, a host from before the route answers it as its generic route miss.
        let older = read_item(&host.answering(&row, route_miss(&row)), &row).await;
        assert_eq!(kind_and_text(&older), ("payload", payload_text.as_str()), "{host:?}");
        assert!(!older.contains_key("running"));
        let own = read_item(&host.answering(&row, refused(404, "ITEM_NOT_FOUND", "No tool call behind item.")), &row).await;
        assert_eq!(kind_and_text(&own), ("payload", payload_text.as_str()), "{host:?}");
        // Any other failure of the join keeps its code; a body that is neither a join nor a window of one is INTERNAL.
        let args = json!({ "itemId": id_of(&row) });
        let restarting = host.answering(&row, refused(503, "HOST_UNAVAILABLE", "The agent host is restarting."));
        assert_eq!(refusal(&restarting, args.clone()).await.code, "HOST_UNAVAILABLE", "{host:?}");
        assert_eq!(refusal(&host.answering(&row, reply(200, json!({ "output": 7 }))), args).await.code, "INTERNAL", "{host:?}");
    }
}

/// ${host}: a live Claude Bash call streams its result's text as a command's output: a result given as blocks reads back through the join
#[rt::test]
async fn block_result_reads_back_through_the_join() {
    for host in HOSTS {
        // As the Claude normaliser writes it: the completion keeps the tool_result block, and the result's text went out as a `command_output`
        // delta on the call's own item, which ingestion wrote as a tool.output row.
        let result = json!({ "type": "tool_result", "tool_use_id": "call-1", "content": [{ "type": "text", "text": "a.ts\nb.ts\n" }] });
        let blocks = command_row(json!({ "toolName": "Bash", "input": { "command": "ls" }, "result": result }));
        let page = read_item(&host.answering(&blocks, joined("call-1", "a.ts\nb.ts\n", true)), &blocks).await;
        assert_eq!(kind_and_text(&page), ("command-output", "a.ts\nb.ts\n"), "{host:?}");
        assert!(!page.contains_key("running"));
    }
}

/// ${host}: a file change is never command-output: a Write whose result streamed as file_change_output answers its payload
#[rt::test]
async fn file_change_is_never_command_output() {
    const CREATED: &str = "File created successfully at: /w/c.txt";
    for host in HOSTS {
        // Claude streams every Edit/Write result's text as `file_change_output` (fixture 14a): the host would join it, but it is no command's
        // output. The payload, the edit's input included, is what the GUI's viewer shows.
        let data = json!({
            "toolName": "Write",
            "input": { "file_path": "/w/c.txt", "content": "c\n" },
            "result": { "type": "tool_result", "tool_use_id": "w1", "content": CREATED },
        });
        let payload = json!({ "itemType": "file_change", "toolUseId": "w1", "title": "Write", "status": "completed", "data": data });
        let write = tool_row("tool.completed", "tool.completed", payload);
        let api = host.answering(&write, joined("w1", CREATED, true));
        let page = read_item(&api, &write).await;
        assert_eq!(kind_and_text(&page), ("payload", pretty(&write["payload"]).as_str()), "{host:?}");
        assert!(text_of(&page).contains(r#""file_path": "/w/c.txt""#));
        assert!(!asked(&api, |path| path.ends_with("/output")), "the join was never read");
        // A chunk: only a command's (`command_output`) is joined; a file change's is its payload as it is.
        let chunk = |id: &str, stream_kind: &str, delta: &str| {
            tool_row("tool.output", "Tool output", json!({ "toolUseId": id, "streamKind": stream_kind, "delta": delta }))
        };
        let edit_chunk = chunk("w1", "file_change_output", CREATED);
        let page = read_item(&host.answering(&edit_chunk, joined("w1", CREATED, true)), &edit_chunk).await;
        assert_eq!(kind_and_text(&page), ("payload", pretty(&edit_chunk["payload"]).as_str()), "{host:?}");
        let bash_chunk = chunk("b1", "command_output", "a\n");
        let page = read_item(&host.answering(&bash_chunk, joined("b1", "a\nb\n", false)), &bash_chunk).await;
        assert_eq!(kind_and_text(&page), ("command-output", "a\nb\n"), "{host:?}");
        assert_eq!(page["running"], true, "{host:?}");
    }
}

/// ${host}: an offset at the end of the join reads nothing more; one past it is refused, naming totalBytes
#[rt::test]
async fn offset_past_the_joins_end_is_refused() {
    for host in HOSTS {
        let row = shell_done();
        let api = host.answering(&row, joined("bgshell:task-1", SHELL_OUTPUT, true));
        let expected = json!({ "itemId": id_of(&row), "kind": "command-output", "text": "", "offset": 31, "totalBytes": 31 });
        assert_eq!(Value::Object(read(&api, json!({ "itemId": id_of(&row), "offset": 31 })).await), expected, "{host:?}");
        // Past the end, near or far: a huge offset is the same refusal.
        for offset in [json!(32), json!(THREAD_ITEM_OUTPUT_MAX_BYTES + 1), json!(1e20), json!(1e21)] {
            let error = refusal(&api, json!({ "itemId": id_of(&row), "offset": offset })).await;
            assert_eq!(error.code, "INVALID_ARGUMENT", "{host:?} {offset}");
            assert!(error.message.contains("is past the end: this output is 31 bytes (totalBytes)"), "{offset}: {}", error.message);
        }
    }
}

/// a windowing host and a host that ignores the window answer the same pages, byte for byte, at every window size
#[rt::test]
async fn both_hosts_answer_the_same_pages() {
    let payload = json!({ "itemType": "command_execution", "toolUseId": "call-1", "title": "make", "status": "inProgress" });
    let started = tool_row("tool.started", "tool.started", payload);
    let outputs = [
        escape_heavy(3_000),
        "語".repeat(20_000),
        "😀é!\n".repeat(9_000),
        // TS joins lone surrogates here, which read as U+FFFD, three bytes, on both sides; a Rust string already holds them so.
        "lone \u{fffd} high, lone \u{fffd} low, \u{fffd}\u{fffd}\u{fffd}\n".repeat(1_500),
        control_characters(),
    ];
    for (i, whole) in outputs.iter().enumerate() {
        let head = |units: i64| rt::str16::slice(whole, 0, units).to_string();
        // Narrow windows over a head of the output (a page per character or so), wide ones over all of it.
        for (max_bytes, output) in [(1, head(24)), (2, head(24)), (3, head(24)), (5, head(48)), (40_000, whole.clone()), (55_000, whole.clone())] {
            let mut answer = joined("call-1", &output, i % 2 == 0);
            answer.body["truncated"] = json!(i == 3);
            let id = id_of(&started);
            let (_, local) = read_all(&Host::IgnoresTheWindow.answering(&started, answer.clone()), id, Some(max_bytes)).await;
            let (text, remote) = read_all(&Host::Windows.answering(&started, answer), id, Some(max_bytes)).await;
            assert_eq!(remote, local, "output {i} at maxBytes {max_bytes}");
            assert_eq!(text, output, "output {i} at maxBytes {max_bytes}: byte-exact");
            remote.iter().for_each(assert_uncut);
        }
    }
}

/// a window the host could not have cut is INTERNAL: out of place, past maxBytes or totalBytes, empty before the end
#[rt::test]
async fn impossible_window_is_internal() {
    let row = shell_done();
    let host = Host::IgnoresTheWindow;
    let with_id = |args: Value| {
        let mut call = json!({ "itemId": id_of(&row) });
        json::spread(call.as_object_mut().unwrap(), &args);
        call
    };
    // SHELL_OUTPUT is 31 bytes; each window below claims to be part of it.
    let insane = [
        (json!({ "offset": 1, "text": "ake" }), json!({ "offset": 0 })),
        (json!({ "offset": 6, "text": "entering" }), json!({ "offset": 10 })),
        (json!({ "offset": 0, "text": "make: entering" }), json!({ "offset": 0, "maxBytes": 4 })),
        (json!({ "offset": 28, "text": "linked\n" }), json!({ "offset": 28 })),
        (json!({ "offset": 0, "text": "" }), json!({ "offset": 0 })),
        (json!({ "offset": 29, "text": "" }), json!({ "offset": 31 })),
        (json!({ "offset": 0, "text": "make", "totalBytes": THREAD_ITEM_OUTPUT_MAX_BYTES + 1 }), json!({ "offset": 0 })),
    ];
    for (over, args) in insane {
        let mut body = json!({
            "toolUseId": "bgshell:task-1", "offset": 0, "text": "make", "totalBytes": 31, "nextOffset": 4, "complete": true, "truncated": false,
        });
        json::spread(body.as_object_mut().unwrap(), &over);
        let error = refusal(&host.answering(&row, reply(200, body)), with_id(args)).await;
        assert_eq!((error.code.as_str(), error.message.as_str()), ("INTERNAL", "Expected a window of a tool call's streamed output."), "{over}");
    }
    // What the host's rules allow: a window moved back to the lead byte of the character the offset falls in (at most three bytes), one whole
    // character wider than a narrow maxBytes, and the end.
    let cjk = json!({ "toolUseId": "bgshell:task-1", "complete": false, "truncated": false, "totalBytes": 9 });
    let window = |over: Value| {
        let mut body = cjk.clone();
        json::spread(body.as_object_mut().unwrap(), &over);
        host.answering(&row, reply(200, body))
    };
    let answer = |over: Value| {
        let mut answer = json!({ "itemId": id_of(&row), "kind": "command-output", "totalBytes": 9, "running": true });
        json::spread(answer.as_object_mut().unwrap(), &over);
        answer
    };
    let moved = window(json!({ "offset": 3, "text": "語", "nextOffset": 6 }));
    let page = read(&moved, with_id(json!({ "offset": 5, "maxBytes": 1 }))).await;
    assert_eq!(Value::Object(page), answer(json!({ "text": "語", "offset": 3, "nextOffset": 6 })));
    let end = read(&window(json!({ "offset": 9, "text": "" })), with_id(json!({ "offset": 9 }))).await;
    assert_eq!(Value::Object(end), answer(json!({ "text": "", "offset": 9 })));
}
