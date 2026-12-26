//! Port of apps/daemon/src/mcp/tools/output.integration.test.ts
//!
//! Real host fold/retention must keep transcript output references readable as the command grows or ages out.
use crate::common::*;
use crate::mcp_host::{THREAD, host_api, open_turn, run_tool, sink, tool_named, turn_ready, wire};
use orq_api_5::api_pkg::SessionSummary;
use orq_mcp_3::mcp::fixtures::chat_summary;
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_tools_3::mcp::tools::output::output_family;
use orq_mcp_tools_3::mcp::tools::sessions::sessions_family;
use rt::uri::decode_uri_component;

const SHELL: &str = "bgshell:task-1";

/// The item routes, backed by the real host.
fn item_api(host: &TestHost) -> Rc<FakeDaemonApi> {
    host_api(
        host,
        SessionSummary { id: THREAD.into(), ..chat_summary() },
        Rc::new(|host, path, query| {
            Box::pin(async move {
                let Some(found) = rt::re!(r"^\/api\/sessions\/([^/]+)\/items\/([^/]+)(\/output)?$").exec(&path) else { return Ok(None) };
                if decode_uri_component(found.str(1))? != THREAD {
                    return Ok(None);
                }
                let item_id = decode_uri_component(found.str(2))?;
                let missing = |code: &str, message: String| wire(404, &json!({ "error": { "code": code, "message": message } }));
                if found.get(3).is_none() {
                    let item = host.orchestrator.read_item(THREAD, &item_id).await?;
                    let gone = || missing("THREAD_NOT_FOUND", format!("No item '{item_id}'."));
                    return Ok(Some(item.map_or_else(gone, |item| wire(200, &json!({ "item": item })))));
                }
                let number = |name: &str| query.get(name).map(|value| value.parse().unwrap());
                let window = ThreadItemOutputWindowQuery { offset: number("offset"), max_bytes: number("maxBytes") };
                let joined = host.orchestrator.read_tool_output_window(THREAD, &item_id, window).await?;
                let gone = || missing("ITEM_NOT_FOUND", format!("No tool call behind item '{item_id}'."));
                Ok(Some(joined.map_or_else(gone, |joined| wire(200, &joined))))
            })
        }),
    )
}
async fn read_transcript(api: &Rc<FakeDaemonApi>, agent_id: &str) -> Vec<Value> {
    let tool = tool_named(&sessions_family(), "read_transcript");
    let read = run_tool(&tool, json!({ "sessionId": THREAD, "agentId": agent_id }), api.clone()).await;
    read["entries"].as_array().unwrap().iter().filter(|entry| entry["kind"] == "tool").cloned().collect()
}
async fn read_output(api: &Rc<FakeDaemonApi>, args: Value) -> Value {
    run_tool(&tool_named(&output_family(), "read_tool_output"), args, api.clone()).await
}

/// One row of the call `tool_use_id`, as ingestion writes it: its own item id, stamped with its agent.
fn call_row(host: &TestHost, id: &str, (agent_id, tool_use_id, summary): (&str, &str, &str), activity_kind: &str, payload: Value) -> DomainEvent {
    host.clock.advance(1);
    let mut row_payload = json!({ "toolUseId": tool_use_id });
    row_payload.as_object_mut().unwrap().extend(payload.as_object().unwrap().clone());
    let summary = if activity_kind == "tool.output" { "Tool output" } else { summary };
    let row = json!({
        "id": id, "activityKind": activity_kind, "summary": summary, "payload": row_payload, "turnId": "turn-1", "agentId": agent_id,
    });
    activity_event(&format!("ev-{id}"), THREAD, &host.clock.now_iso(), row)
}
/// One of the shell's rows, stamped with the task as its agent.
fn shell_row(host: &TestHost, id: &str, activity_kind: &str, payload: Value) -> DomainEvent {
    call_row(host, id, ("task-1", SHELL, "Background shell"), activity_kind, payload)
}
/// The subagent whose window a test fills past its cap.
const AGENT: &str = "agent-1";
/// One of [`AGENT`]'s rows of the call `tool_use_id`.
fn agent_call_row(host: &TestHost, id: &str, tool_use_id: &str, activity_kind: &str, payload: Value) -> DomainEvent {
    call_row(host, id, (AGENT, tool_use_id, "Command run"), activity_kind, payload)
}
fn output_chunk(delta: &str) -> Value {
    json!({ "streamKind": "command_output", "delta": delta })
}

fn shell_data() -> Value {
    json!({ "toolName": "Bash", "input": { "command": "make -j8", "description": "Build" }, "background": true })
}
const CHUNKS: [&str; 3] = ["make: entering\n", "  [ 50%] cc a.o\n", "\n  [100%] linked\n"];

/// A thread whose one turn launched a background shell that has streamed three chunks.
async fn shell_thread() -> TestHost {
    let host = create_test_host(Default::default());
    host.create_thread(Default::default()).await.unwrap();
    open_turn(&host, "ask", "build it in the background", "turn-1").await;
    let start = json!({ "itemType": "command_execution", "title": "Background shell", "status": "inProgress", "agentId": "task-1", "data": shell_data() });
    let mut rows = vec![shell_row(&host, "shell-start", "tool.started", start)];
    rows.extend(CHUNKS.iter().enumerate().map(|(i, delta)| shell_row(&host, &format!("chunk-{i}"), "tool.output", output_chunk(delta))));
    sink(&host, rows).await;
    sink(&host, vec![turn_ready(&host, "turn-1")]).await;
    host.settle().await.unwrap();
    host
}

/// a background shell's output through read_transcript and read_tool_output, against the real orchestrator > a running shell grows between two pages: the next page continues at the last one's end, until it finishes
#[rt::test]
async fn a_running_shell_grows_between_two_pages_the_next_page_continues_at_the_last_ones_end_until_it_finishes() {
    let host = shell_thread().await;
    let api = item_api(&host);
    // The shell's one tool entry in its own drill-in, as read_transcript returns it.
    let tools = read_transcript(&api, "task-1").await;
    assert_eq!(tools.len(), 1);
    assert_eq!((&tools[0]["tool"]["status"], &tools[0]["outputItemId"]), (&json!("inProgress"), &json!("shell-start")));
    let page = async |offset: usize, max_bytes: i64| {
        read_output(&api, json!({ "sessionId": THREAD, "itemId": "shell-start", "offset": offset, "maxBytes": max_bytes })).await
    };
    let so_far = CHUNKS.concat();
    let first = page(0, 1_000).await;
    let end = so_far.len();
    assert_eq!(first, json!({ "itemId": "shell-start", "kind": "command-output", "text": so_far, "offset": 0, "totalBytes": end, "running": true }));
    // Two more chunks land while the caller reads; the next page starts where the first one ended.
    let late = ["  [ 99%] cc z.o\n", "installed \u{1F4E6}\n"];
    sink(&host, late.iter().enumerate().map(|(i, delta)| shell_row(&host, &format!("late-{i}"), "tool.output", output_chunk(delta))).collect()).await;
    host.settle().await.unwrap();
    let grown = "  [ 99%] cc z.o\ninstalled \u{1F4E6}\n";
    let total = end + grown.len();
    let second = page(end, 1_000).await;
    assert_eq!(second, json!({ "itemId": "shell-start", "kind": "command-output", "text": grown, "offset": end, "totalBytes": total, "running": true }));
    // Narrow windows over the same span join to the same bytes, the 4-byte character never split.
    let (mut text, mut offset) = (String::new(), Some(end));
    while let Some(at) = offset {
        let narrow = page(at, 3).await;
        text += narrow["text"].as_str().unwrap();
        offset = narrow.get("nextOffset").map(|next| next.as_u64().unwrap() as usize);
    }
    assert_eq!(text, grown);
    let mut data = shell_data();
    data["exitCode"] = json!(0);
    let done = json!({ "itemType": "command_execution", "title": "Background shell", "status": "completed", "agentId": "task-1", "data": data });
    sink(&host, vec![shell_row(&host, "shell-done", "tool.completed", done)]).await;
    host.settle().await.unwrap();
    let done = page(total, 1_000).await;
    assert_eq!(done, json!({ "itemId": "shell-start", "kind": "command-output", "text": "", "offset": total, "totalBytes": total }));
    host.stop().await.unwrap();
}

/// a subagent's command pushed past the cap, through read_transcript and read_tool_output, against the real orchestrator > past the cap a running command loses its start — sixteen later calls of its agent, all more recently active, hold the slots — so its latest chunk is the entry and the id, and its whole output reads back from the log
#[rt::test]
async fn past_the_cap_a_running_command_loses_its_start_so_its_latest_chunk_is_the_entry_and_the_id_and_its_whole_output_reads_back_from_the_log() {
    let host = create_test_host(Default::default());
    host.create_thread(Default::default()).await.unwrap();
    open_turn(&host, "ask", "start the dev server, then build every part", "turn-1").await;
    // 300 rows of the parent's own work: the window's gate (500 activities) is past once the agent's rows come.
    let parent = (0..300).map(|i| {
        host.clock.advance(1);
        let (id, summary) = (format!("parent-{i}"), format!("parent row {i}"));
        let row = json!({ "id": id, "tone": "info", "activityKind": "runtime.warning", "summary": summary, "payload": { "message": summary }, "turnId": "turn-1" });
        activity_event(&id, THREAD, &host.clock.now_iso(), row)
    });
    sink(&host, parent.collect()).await;
    // The agent's dev server starts and prints, then goes quiet...
    let mut lines = String::new();
    let mut served = |id: String, delta: String| {
        lines += &delta;
        agent_call_row(&host, &id, "serve", "tool.output", output_chunk(&delta))
    };
    let start = json!({ "itemType": "command_execution", "title": "npm run dev", "status": "inProgress", "data": { "command": "npm run dev" } });
    let mut rows = vec![agent_call_row(&host, "serve-start", "serve", "tool.started", start)];
    rows.extend((0..10).map(|i| served(format!("serve-{i}"), format!("ready {i}\n"))));
    sink(&host, rows).await;
    // ...while sixteen builds the agent starts after it print on. Its 251st row trims its window: all seventeen openings lie behind the cut, and the
    // builds, more recently active, hold the cap's sixteen slots.
    let starts = (0..16).map(|k| {
        let start = json!({ "itemType": "command_execution", "title": format!("make part-{k}"), "status": "inProgress" });
        agent_call_row(&host, &format!("build-{k}-start"), &format!("build-{k}"), "tool.started", start)
    });
    let prints = (0..224).map(|n| {
        agent_call_row(&host, &format!("build-out-{n}"), &format!("build-{}", n % 16), "tool.output", output_chunk(&format!("built {n}\n")))
    });
    sink(&host, starts.chain(prints).collect()).await;
    // Then the server prints again.
    sink(&host, (0..5).map(|i| served(format!("serve-late-{i}"), format!("request {i} served\n"))).collect()).await;
    host.settle().await.unwrap();
    let ThreadReadResponse::Snapshot { thread } = host.orchestrator.read_thread(THREAD, None, Default::default()).await.unwrap() else {
        panic!("not a snapshot")
    };
    assert!(!thread.items.iter().any(|item| item.id() == "serve-start"), "the call really has lost its retained start");

    let api = item_api(&host);
    let tools = read_transcript(&api, AGENT).await;
    assert!(tools.iter().any(|entry| entry["outputItemId"] == "serve-late-4"), "the retained output chunk links to its full durable output");
    // The whole output, from the log, the chunks the window dropped included.
    let whole = read_output(&api, json!({ "sessionId": THREAD, "itemId": "serve-late-4" })).await;
    assert_eq!((&whole["kind"], &whole["text"], &whole["running"]), (&json!("command-output"), &json!(lines), &json!(true)));
    assert_eq!(whole.get("nextOffset"), None);
    host.stop().await.unwrap();
}
