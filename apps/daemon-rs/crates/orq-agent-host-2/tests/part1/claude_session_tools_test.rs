//! Port of apps/daemon/src/agent-host/adapters/claude/session-tools.test.ts
//!
//! Claude's `orquester` session-tool server (design 2026-10-14 §1.2-§1.4): the in-process SDK server advertises the registered tools and calls
//! them as the thread it was bound to; the launch options carry it, its pre-approval and its instruction block, and nothing secret.
use crate::support::connect_in_process;
use claude_sdk::{McpServerConfig, Options, PermissionResult, SystemPrompt, can_use_tool};
use indexmap::IndexSet;
use mcp_sdk::types::{CallToolRequestParams, ToolListChangedNotificationSchema};
use orq_adapter_claude_2::agent_host::adapters::claude::launch::{BuildClaudeQueryOptionsInput, build_claude_query_options};
use orq_adapter_claude_2::agent_host::adapters::claude::models::to_provider_models;
use orq_adapter_claude_2::agent_host::adapters::claude::session_tools::{
    ClaudeSessionToolsLaunch, ClaudeSessionToolsLaunchKey, CreateClaudeSessionToolsLaunchInput, create_claude_session_tools_launch,
    is_claude_session_tool,
};
use orq_agent_host_2::agent_host::session_tools::testing::{RecordingSessionTools, RecordingSessionToolsOptions, recording_session_tools};
use orq_agent_host_session_tools_2::agent_host::session_tools::{SessionToolsApplied, SessionToolsHost};
use orq_agent_host_support_1::agent_host::host_protocol::SessionToolsManifest;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use orq_auth_1::session_tools::testing::{TEST_INSTRUCTIONS, TestChatTool, test_chat_tool};
use orq_mcp_catalog_1::mcp::catalog::contract::ToolArgs;
use orq_session_tools_1::session_tools::results::json_result;
use rt::abort::{AbortController, AbortSignal};
use rt::{Deferred, json};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;
use zod::z;

async fn launch_on(tools: &Rc<RecordingSessionTools>, thread_id: &str, signal: AbortSignal) -> ClaudeSessionToolsLaunch {
    create_claude_session_tools_launch(CreateClaudeSessionToolsLaunchInput {
        session_tools: tools.clone(),
        thread_id: thread_id.to_owned(),
        launch: ClaudeSessionToolsLaunchKey { home: "system".to_owned(), project: "/p".to_owned() },
        signal,
    })
    .await
    .unwrap()
}

fn only_echo() -> SessionToolsManifest {
    SessionToolsManifest { tools: vec!["echo".to_owned()], ..Default::default() }
}

fn names(launch: &ClaudeSessionToolsLaunch) -> Vec<String> {
    launch.names().iter().cloned().collect()
}

// Claude in-process session-tool server

/// "advertises every registered tool and calls them as its own thread"
#[rt::test(paused)]
async fn advertises_every_tool_and_calls_them_as_its_own_thread() {
    let tools = recording_session_tools(None, Default::default());
    let launch = launch_on(&tools, "thread-1", AbortSignal::never()).await;
    assert_eq!(json::to_value(&launch.server), json!({ "type": "sdk", "name": "orquester" }));
    assert_eq!(launch.instructions, tools.instructions);

    let client = connect_in_process(&launch.server.instance).await;
    let listed = client.list_tools(None).await.unwrap();
    assert_eq!(listed.tools.iter().map(|tool| tool.name.as_str()).collect::<Vec<_>>(), ["echo", "wait_for_cancel", "pixel", "fail"]);
    let call: CallToolRequestParams =
        json::from_value(json!({ "name": "echo", "arguments": { "text": "hi" }, "_meta": { "claudecode/toolUseId": "toolu_42" } })).unwrap();
    let result = client.call_tool_with(call, Default::default()).await.unwrap();
    assert_eq!(json::to_value(&result.content), json!([{ "type": "text", "text": "ran echo for thread-1" }]));
    {
        let calls = tools.calls.borrow();
        assert_eq!(calls[0].thread_id, "thread-1");
        assert_eq!(calls[0].call_id.as_deref(), Some("toolu_42"));
        assert_eq!(calls[0].arguments, json!({ "text": "hi" }));
    }
    client.close().await.unwrap();
}

/// "forwards the arguments raw: an unknown key survives and no default is applied"
#[rt::test(paused)]
async fn forwards_the_arguments_raw() {
    let input = z::shape([("limit", z::number().int().default(20)), ("text", z::string().optional())]);
    let mut paged = TestChatTool::new("paged", input, |_: ToolArgs, _| async { Ok(json_result(ToolArgs::new())) });
    paged.title = Some("Paged".to_owned());
    paged.description = Some("Has a default.".to_owned());
    let tools = recording_session_tools(Some(Rc::new([test_chat_tool(paged)])), Default::default());
    let launch = launch_on(&tools, "thread-1", AbortSignal::never()).await;
    let client = connect_in_process(&launch.server.instance).await;
    // The schema is still advertised in full.
    let listed = json::to_value(&client.list_tools(None).await.unwrap());
    let properties = listed["tools"][0]["inputSchema"]["properties"].as_object().unwrap();
    assert_eq!(json::keys(properties), ["limit", "text"]);
    client.call_tool("paged", json!({ "text": "x", "bogus": true })).await.unwrap();
    assert_eq!(tools.calls.borrow()[0].arguments, json!({ "text": "x", "bogus": true }), "the daemon sees what the model sent");
    client.close().await.unwrap();
}

/// "ending the session aborts a call still in flight"
#[rt::test(paused)]
async fn ending_the_session_aborts_a_call_in_flight() {
    let tools = recording_session_tools(None, Default::default());
    let life = AbortController::new();
    let launch = launch_on(&tools, "thread-1", life.signal()).await;
    let client = connect_in_process(&launch.server.instance).await;
    let called = tools.next_call();
    let calling = client.clone();
    let pending = rt::spawn(async move { calling.call_tool("wait_for_cancel", json!({})).await });
    called.await;
    life.abort();
    let result = pending.await.unwrap();
    assert_eq!(result.is_error, Some(true));
    assert!(tools.calls.borrow()[0].signal.as_ref().unwrap().aborted());
    client.close().await.unwrap();
}

/// "takes a new list in-session: list_changed, answered `live` only once the client re-listed"
#[rt::test(paused)]
async fn takes_a_new_list_in_session() {
    let tools = recording_session_tools(None, Default::default());
    let launch = launch_on(&tools, "thread-1", AbortSignal::never()).await;
    let client = connect_in_process(&launch.server.instance).await;
    let relisted: Rc<RefCell<Vec<Vec<String>>>> = Rc::default();
    // The CLI's behaviour (probed on 2.1.285): the notification makes it list again.
    let (seen, listing) = (relisted.clone(), Rc::downgrade(&client));
    client.set_notification_handler(ToolListChangedNotificationSchema, move |_| {
        let (seen, client) = (seen.clone(), listing.upgrade().unwrap());
        async move {
            let listed = client.list_tools(None).await?;
            seen.borrow_mut().push(listed.tools.into_iter().map(|tool| tool.name).collect());
            Ok(())
        }
    });
    assert!(launch.names().contains("pixel"));
    assert_eq!(tools.apply_manifest("thread-1", only_echo()).await, SessionToolsApplied::Live);
    assert_eq!(*relisted.borrow(), [["echo"]], "the apply resolved on the client's own re-list");
    assert_eq!(names(&launch), ["echo"]);
    client.close().await.unwrap();
}

/// "a client that does not re-list in time: answered truthfully (`next-idle`), never `live`"
#[rt::test(paused)]
async fn a_client_that_does_not_relist_in_time_is_next_idle() {
    let tools = recording_session_tools(None, Default::default());
    let launch = launch_on(&tools, "thread-1", AbortSignal::never()).await;
    let client = connect_in_process(&launch.server.instance).await;
    let heard = Deferred::new();
    let notified = heard.promise();
    client.set_notification_handler(ToolListChangedNotificationSchema, move |_| {
        heard.resolve(());
        async { Ok(()) }
    });
    let applied = tools.apply_manifest("thread-1", only_echo());
    notified.await;
    assert!(!applied.is_settled());
    rt::time::advance(5_000).await;
    assert_eq!(applied.peek(), Some(SessionToolsApplied::NextIdle));
    // The list is still served; the session restarts at its next idle point.
    assert_eq!(names(&launch), ["echo"]);
    client.close().await.unwrap();
    // Not connected at all: nothing to tell, not live.
    let _unconnected = launch_on(&tools, "thread-2", AbortSignal::never()).await;
    assert_eq!(tools.apply_manifest("thread-2", only_echo()).await, SessionToolsApplied::NextIdle);
}

/// "names only the REGISTERED tools of the orquester server as session tools"
#[test]
fn names_only_the_registered_tools_as_session_tools() {
    let names = IndexSet::from(["echo".to_owned()]);
    let is = |tool: &str| is_claude_session_tool(tool, &names);
    assert!(is("mcp__orquester__echo"));
    // A tool of the same-named external `/mcp` (docs/orquester-mcp.md) is not one.
    assert!(!is("mcp__orquester__send_message"));
    assert!(!is("mcp__orquester2__echo"));
    assert!(!is("mcp__github__orquester__echo"));
    assert!(!is("Bash"));
}

// Claude launch options with session tools

fn options_with(session_tools: Option<ClaudeSessionToolsLaunch>) -> Options {
    let models = to_provider_models(&json!([{ "value": "default", "displayName": "Default" }]));
    let env = [("PATH".to_owned(), "/usr/bin".to_owned())].into_iter().collect();
    let allow = can_use_tool(|_, _, _| async { Ok(Some(PermissionResult::allow(json!({})))) });
    let base = BuildClaudeQueryOptionsInput::new(
        "/work",
        "/usr/local/bin/claude",
        env,
        RuntimeMode::ApprovalRequired,
        models,
        "/work/.attachments",
        allow,
    );
    build_claude_query_options(BuildClaudeQueryOptionsInput { session_tools, ..base }).options
}

/// `options.systemPrompt.append`, of the preset.
fn append(options: &Options) -> &str {
    match &options.system_prompt {
        Some(SystemPrompt::Preset { append: Some(append), .. }) => append,
        other => panic!("{other:?}"),
    }
}

/// `options.settings.deniedMcpServers`.
fn denied(options: &Options) -> Value {
    options.settings.as_ref().unwrap()["deniedMcpServers"].clone()
}

/// "attach the in-process server, its pre-approval and its instruction block"
#[rt::test(paused)]
async fn options_attach_the_server_its_pre_approval_and_its_instructions() {
    let tools = recording_session_tools(None, Default::default());
    let launch = launch_on(&tools, "t", AbortSignal::never()).await;
    let options = options_with(Some(launch.clone()));
    let servers = options.mcp_servers.as_ref().unwrap();
    assert_eq!(servers.keys().collect::<Vec<_>>(), ["orquester"]);
    let McpServerConfig::Sdk(server) = &servers["orquester"] else { panic!("not in process") };
    assert!(Rc::ptr_eq(&server.instance, &launch.server.instance));
    // Each registered tool by name, never the server-wide `mcp__orquester`.
    assert_eq!(
        options.allowed_tools.as_deref().unwrap(),
        ["mcp__orquester__echo", "mcp__orquester__wait_for_cancel", "mcp__orquester__pixel", "mcp__orquester__fail"]
    );
    assert!(append(&options).starts_with("You are running inside Orquester's agent chat"));
    assert!(append(&options).ends_with(TEST_INSTRUCTIONS));
    // `strictMcpConfig` stays unset: the user's own servers keep loading.
    assert_eq!(options.strict_mcp_config, None);
    // Nothing that reaches argv carries a credential: the SDK serialises an `sdk` server as its type and name only, and there is no token at
    // all.
    assert_eq!(json::to_value(server), json!({ "type": "sdk", "name": "orquester" }));
    // A user-config server named `orquester` never connects (it would race ours, Task 6 probe); nothing else is denied without a manifest
    // denial.
    assert_eq!(denied(&options), json!([{ "serverName": "orquester" }]));
    assert_eq!(options.disallowed_tools, None);
}

/// "deny every daemon-pointing server twice: the server-level rule and deniedMcpServers (§12.1)"
#[rt::test(paused)]
async fn options_deny_every_daemon_pointing_server_twice() {
    let deny = ["orquester_remote", "my.remote", "orquester"].map(str::to_owned).to_vec();
    let tools = recording_session_tools(None, RecordingSessionToolsOptions { deny, instructions: None });
    let options = options_with(Some(launch_on(&tools, "t", AbortSignal::never()).await));
    // `mcp__orquester` would remove our own server's tools: never.
    assert_eq!(options.disallowed_tools.as_deref().unwrap(), ["mcp__orquester_remote", "mcp__my_remote"]);
    assert_eq!(denied(&options), json!([{ "serverName": "orquester" }, { "serverName": "orquester_remote" }, { "serverName": "my.remote" }]));
}

/// "without session tools, nothing changes"
#[test]
fn options_without_session_tools_change_nothing() {
    let options = options_with(None);
    assert_eq!(json::to_value(&options.mcp_servers), json!({}));
    assert_eq!(options.allowed_tools, None);
    assert!(!append(&options).contains("## Orquester"));
}
