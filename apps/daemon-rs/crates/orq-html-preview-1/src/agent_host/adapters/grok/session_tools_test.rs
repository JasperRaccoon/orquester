//! Port of apps/daemon/src/agent-host/adapters/grok/session-tools.test.ts
//!
//! Grok's `orquester` session-tool wiring, pure parts (design 2026-10-14 §1.2–§1.4): the ACP `mcpServers` entry and `_meta.rules`, the recognition of
//! a session tool's call, and the raw-frame redaction of its credential.
use super::fixtures::{agent_frames, read_capture};
use indexmap::IndexSet;
use orq_adapter_grok_2::agent_host::adapters::grok::session_tools::{
    GrokSessionToolsLaunch, GrokToolCallView, grok_session_mcp_servers, grok_session_meta, grok_session_tool_name, is_grok_session_tool_call,
};
use orq_adapter_grok_3::agent_host::adapters::grok::acp::redact::{RedactAcpOptions, redact_acp_frame};
use rt::json;
use serde_json::{Value, json};

fn launch() -> GrokSessionToolsLaunch {
    GrokSessionToolsLaunch {
        url: Some("http://127.0.0.1:4711/mcp".to_owned()),
        authorization: Some("Bearer cred-0123456789abcdef".to_owned()),
        instructions: "## Orquester".to_owned(),
        tool_names: IndexSet::from(["echo".to_owned()]),
        ..GrokSessionToolsLaunch::default()
    }
}

/// The bare name a `{title, _meta, rawInput}` call names, without an earlier `use_tool` frame.
fn name_of(call: &Value) -> Option<String> {
    name_after(call, false)
}
fn name_after(call: &Value, uses_tool: bool) -> Option<String> {
    let view = GrokToolCallView { title: call.get("title").and_then(Value::as_str), meta: call.get("_meta"), raw_input: call.get("rawInput") };
    let name = grok_session_tool_name(Some(view), uses_tool);
    assert_eq!(is_grok_session_tool_call(Some(view), uses_tool), name.is_some());
    name
}

/// `{ ...base, ...overrides }`.
fn with(base: &Value, overrides: Value) -> Value {
    let mut merged = base.clone();
    json::spread(merged.as_object_mut().unwrap(), &overrides);
    merged
}

/// the mcpServers entry is ACP http, named orquester, with the bearer as a header
#[test]
fn the_mcp_servers_entry() {
    let expected = json!([{
        "type": "http",
        "name": "orquester",
        "url": "http://127.0.0.1:4711/mcp",
        "headers": [{ "name": "Authorization", "value": "Bearer cred-0123456789abcdef" }],
    }]);
    assert_eq!(json::to_value(&grok_session_mcp_servers(Some(&launch()), None)), expected);
    assert_eq!(json::to_value(&grok_session_mcp_servers(None, None)), json!([]));
}

/// a denied server is shadowed by a same-named entry on the inert endpoint (§12.1; never our own name)
#[test]
fn a_denied_server_is_shadowed() {
    let launch = GrokSessionToolsLaunch {
        deny: Some(["orquester_remote", "orquester", "orquester_remote"].map(str::to_owned).to_vec()),
        denied_url: Some("http://127.0.0.1:4711/mcp/denied".to_owned()),
        ..launch()
    };
    let servers = json::to_value(&grok_session_mcp_servers(Some(&launch), None));
    let servers = servers.as_array().unwrap();
    let shadow = json!({ "type": "http", "name": "orquester_remote", "url": "http://127.0.0.1:4711/mcp/denied", "headers": [] });
    assert_eq!(servers[1..], [shadow]);
    assert_eq!(servers[0]["name"], "orquester");
    // No credential travels to a shadow.
    assert!(!json::stringify(&servers[1..]).contains("cred-"));
}

/// the instruction block is `_meta.rules`, absent when empty
#[test]
fn the_instruction_block_is_meta_rules() {
    assert_eq!(json::to_value(&grok_session_meta(Some(&launch()))), json!({ "rules": "## Orquester" }));
    assert_eq!(grok_session_meta(Some(&GrokSessionToolsLaunch { instructions: String::new(), ..launch() })), None);
    assert_eq!(grok_session_meta(None), None);
}

/// a session tool's call is recognised by its exact name, never a substring
#[test]
fn a_session_tools_call_is_recognised_by_its_exact_name() {
    let meta = |name: &str, namespace: Option<&str>| {
        let mut tool = json!({ "name": name });
        if let Some(namespace) = namespace {
            tool["namespace"] = namespace.into();
        }
        json!({ "x.ai/tool": tool })
    };
    let recognised = |title: Value, meta: Value| name_of(&json!({ "title": title, "_meta": meta })).is_some();
    assert!(recognised(Value::Null, meta("orquester__echo", None)));
    assert!(recognised(Value::Null, meta("echo", Some("orquester"))));
    assert!(recognised(json!("orquester__echo"), Value::Null));
    assert!(!recognised(json!("Run orquester__echo now"), Value::Null));
    assert!(!recognised(json!("write"), meta("write", Some("opencode"))));
    assert!(!recognised(Value::Null, meta("linear__get_issue", None)));
    assert!(!is_grok_session_tool_call(None, false));
    assert_eq!(name_of(&json!({ "title": null, "_meta": meta("orquester__echo", None) })).as_deref(), Some("echo"));
    assert_eq!(name_of(&json!({ "title": "write", "_meta": null })), None);
}

/// a call through Grok's use_tool meta-tool is recognised by its tool_name argument
#[test]
fn a_use_tool_call_is_recognised_by_its_argument() {
    // Fixture 32 (`32-mcp-use-tool-call.ndjson`): the first frame is titled and `_meta`-named `use_tool`, the qualified catalog key is in `rawInput`;
    // the update after it keeps the vendor block; the end has none.
    let use_tool = json!({ "x.ai/tool": { "version": 1, "name": "use_tool", "kind": "use_tool", "namespace": "grok_build" } });
    let raw_input = json!({ "tool_name": "orquester__html_render", "tool_input": { "title": "Chart" } });
    assert_eq!(name_of(&json!({ "title": "use_tool", "_meta": use_tool, "rawInput": raw_input })).as_deref(), Some("html_render"));
    // A frame without the vendor block counts only when an earlier one said `use_tool`.
    let bare = json!({ "title": null, "_meta": null, "rawInput": with(&raw_input, json!({ "variant": "UseTool" })) });
    assert_eq!(name_of(&bare), None);
    assert_eq!(name_after(&bare, true).as_deref(), Some("html_render"));
    assert!(name_of(&json!({ "title": "use_tool", "_meta": null, "rawInput": raw_input })).is_some());
    // Another server through use_tool, or a `tool_name` argument of any other tool.
    assert_eq!(name_of(&json!({ "title": "use_tool", "_meta": use_tool, "rawInput": { "tool_name": "serena__find_symbol" } })), None);
    assert_eq!(name_of(&json!({ "title": "read_file", "_meta": null, "rawInput": raw_input })), None);
}

/// fixture 33: the captured permission request for an MCP use_tool call names the session tool
#[test]
fn fixture_33_the_permission_request_names_the_session_tool() {
    let frames = agent_frames(&read_capture("33-mcp-use-tool-permission.ndjson"));
    let request = frames.iter().find(|frame| frame.method.as_deref() == Some("session/request_permission")).expect("the capture holds the request");
    let tool_call = &request.params.as_ref().unwrap()["toolCall"];
    assert_eq!(name_of(tool_call).as_deref(), Some("echo"));
    // Either half alone suffices: the title, or the vendor block with tool_name.
    assert_eq!(name_of(&with(tool_call, json!({ "title": "use_tool" }))).as_deref(), Some("echo"));
    assert_eq!(name_of(&with(tool_call, json!({ "rawInput": {} }))).as_deref(), Some("echo"));
    // Without the vendor block and the qualified title, an argument names nothing.
    let marked = with(tool_call, json!({ "title": "use_tool", "_meta": null }));
    assert_eq!(name_of(&marked).as_deref(), Some("echo"), "title use_tool is the marker");
    assert_eq!(name_of(&with(tool_call, json!({ "title": "read_file", "_meta": null }))), None);
}

/// the raw log masks an MCP server's headers like its env
#[test]
fn the_raw_log_masks_an_mcp_servers_headers() {
    let frame = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "session/new",
        "params": { "cwd": "/w", "mcpServers": grok_session_mcp_servers(Some(&launch()), None), "_meta": { "rules": "## Orquester" } },
    });
    let redacted = json::stringify(&redact_acp_frame(&frame, RedactAcpOptions::default()));
    assert!(!redacted.contains("cred-0123456789abcdef"));
    assert!(redacted.contains("http://127.0.0.1:4711/mcp"), "only the secret goes");
    assert!(redacted.contains("Authorization"), "the header's name stays");
}
