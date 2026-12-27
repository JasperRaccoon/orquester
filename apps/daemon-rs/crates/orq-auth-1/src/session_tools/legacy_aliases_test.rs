//! Port of apps/daemon/src/session-tools/legacy-aliases.test.ts: an old agent host's names reach the catalog tools that replaced them WITH THE OLD
//! SEMANTICS, through the one executor (gate and turn policy as the target's), and only once the catalog no longer serves the old name itself.
use super::*;
use mcp_sdk::types::CallToolResult;
use orq_agent_host_session_tools_1::agent_host::session_tools::legacy_definitions::LEGACY_SESSION_TOOL_DEFINITIONS;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use orq_config_3::config_pkg::AgentAdapterId;
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_7::mcp::executor::{CallEnv, ExecutorDeps, ToolCall, execute_tool_call};
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, Audience, MUTATING, OrquesterTool, READ_ONLY, ScopeClaim, ScopeReads, ThreadCaller, Tier, ToolArgs, ToolCaller, ToolResultKind,
    ToolSpec, ToolsetId, define_tool,
};
use rt::abort::AbortSignal;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use zod::{Schema, ZodRawShape, z};

fn caller() -> ThreadCaller {
    ThreadCaller {
        thread_id: "me".into(),
        title: "Old host chat".into(),
        project_path: String::new(),
        workspace: String::new(),
        cwd: "/tmp".into(),
        box_paths: None,
        project_box_id: None,
        agent_id: AgentAdapterId::Claude,
        call_id: "c1".into(),
        runtime_mode: RuntimeMode::FullAccess,
        planning: false,
        workflow_owned: false,
        exchange: None,
        delivered: None,
    }
}

/// One run of a stand-in: `(tool, args, legacyAlias)`.
type Run = (String, Value, Option<String>);

struct Targets {
    runs: Rc<RefCell<Vec<Run>>>,
    by_name: Rc<HashMap<String, AnyOrquesterTool>>,
}
impl Targets {
    fn lookup(&self, name: &str) -> Option<AnyOrquesterTool> {
        self.by_name.get(name).cloned()
    }
}

fn no_claim() -> ScopeClaim {
    ScopeClaim { reads: ScopeReads::None, ..ScopeClaim::default() }
}

/// Stand-ins for the replacing catalog tools (their spec §4 input sketches); each records its call.
fn targets() -> Targets {
    let runs: Rc<RefCell<Vec<Run>>> = Rc::default();
    let target = |name: &str, input: ZodRawShape, tier: Tier| {
        let runs = runs.clone();
        let ran = name.to_owned();
        let spec = ToolSpec {
            name: name.into(),
            title: name.into(),
            description: name.into(),
            input,
            audiences: vec![Audience::External, Audience::Chat],
            toolset: ToolsetId::Core,
            tier: tier.into(),
            annotations: if tier == Tier::Read { READ_ONLY } else { MUTATING },
            result_kind: ToolResultKind::Json,
        };
        define_tool(OrquesterTool::new(
            spec,
            |_: ToolArgs, _| async { Ok(no_claim()) },
            move |args: ToolArgs, ctx| {
                runs.borrow_mut().push((ran.clone(), Value::Object(args), ctx.legacy_alias.clone()));
                let answer = ToolArgs::from_iter([("ran".to_owned(), json!(ran))]);
                async move { Ok(answer) }
            },
        ))
    };
    let text = || z::string().optional();
    let number = || z::number().optional();
    let reply = || z::enum_(["wait", "notify", "none"]).optional();
    let create: Vec<(&str, Schema)> = vec![
        ("project", text()),
        ("prompt", text()),
        ("reply", reply()),
        ("delegate", z::boolean().optional()),
        ("timeoutSeconds", number()),
        ("agent", text()),
        ("model", text()),
        ("options", z::record_of(z::union([z::string(), z::boolean()])).optional()),
        ("accountId", text()),
        ("runtimeMode", text()),
        ("title", text()),
    ];
    let transcript = [
        ("sessionId", z::string()),
        ("turns", number()),
        ("beforeTurn", number()),
        ("include", z::array(z::string()).optional()),
        ("maxChars", number()),
    ];
    let send = [("sessionId", z::string()), ("text", text()), ("reply", reply()), ("timeoutSeconds", z::number().int().max(600.0).optional())];
    let fork = [("sessionId", text()), ("throughTurn", number()), ("messageId", text()), ("title", text())];
    let tools = [
        target("list_sessions", z::shape([("project", text()), ("limit", z::number().int().optional())]), Tier::Read),
        target("read_transcript", z::shape(transcript), Tier::Read),
        target("create_session", z::shape(create), Tier::Act),
        target("list_agents", z::shape([("agent", text()), ("model", text()), ("query", text())]), Tier::Read),
        target("send_message", z::shape(send), Tier::Act),
        target("wait_for_session", z::shape([("sessionId", text()), ("timeoutSeconds", number())]), Tier::Read),
        target("control_session", z::shape([("sessionId", z::string()), ("action", z::enum_(["interrupt", "stop_task", "close"]))]), Tier::Act),
        target("fork_session", z::shape(fork), Tier::Act),
        target("merge_back_session", z::shape([("sessionId", text()), ("text", text())]), Tier::Act),
        target("get_session", z::shape([("sessionId", z::string())]), Tier::Read),
    ];
    Targets { runs, by_name: Rc::new(tools.into_iter().map(|tool| (tool.name.clone(), tool)).collect()) }
}

async fn call(name: &str, args: Value) -> (CallToolResult, Vec<Run>) {
    let rig = targets();
    let by_name = rig.by_name.clone();
    let deps = ExecutorDeps {
        lookup: Some(Rc::new(move |name, _| chat_tool_by_name(name, Some(&|name| by_name.get(name).cloned())))),
        approvals: Some(None),
        ..Default::default()
    };
    let env = CallEnv { caller: ToolCaller::Thread(caller()), api: FakeDaemonApi::new(), signal: AbortSignal::never(), principal: None };
    let result = execute_tool_call(&deps, ToolCall::new(name, args), env).await;
    (result, rig.runs.take())
}

/// an old host on this daemon: every name of the old server (the frozen definitions) is the catalog's own tool or an alias
#[rt::test]
async fn every_name_of_the_old_server_is_known() {
    assert!(!LEGACY_SESSION_TOOL_DEFINITIONS.is_empty());
    for tool in LEGACY_SESSION_TOOL_DEFINITIONS.iter() {
        assert!(chat_tool_by_name(&tool.name, None).is_some(), "{}", tool.name);
    }
}

/// thread_send without wait steers as before (reply none); with wait it waits WITHOUT the notify conversion
#[rt::test]
async fn thread_send_keeps_its_semantics() {
    let (plain, runs) = call("thread_send", json!({ "threadId": "t2", "text": "hi" })).await;
    assert_eq!(plain.is_error, None);
    assert_eq!(runs, [("send_message".into(), json!({ "sessionId": "t2", "text": "hi", "reply": "none" }), None)]);
    let (_, runs) = call("thread_send", json!({ "threadId": "t2", "text": "hi", "wait": true, "timeoutSeconds": 30 })).await;
    let args = json!({ "sessionId": "t2", "text": "hi", "reply": "wait", "timeoutSeconds": 30 });
    assert_eq!(runs, [("send_message".into(), args, Some("thread_send".into()))]);
}

/// thread_create and delegate_task open a chat that delivers nothing (reply none); a delegate is marked
#[rt::test]
async fn created_chats_deliver_nothing() {
    let (_, runs) = call("thread_create", json!({ "prompt": "do it", "agent": "codex", "title": "T" })).await;
    assert_eq!(runs[0].1, json!({ "prompt": "do it", "agent": "codex", "title": "T", "reply": "none" }));
    let (_, runs) = call("delegate_task", json!({ "prompt": "task", "runtimeMode": "auto" })).await;
    assert_eq!(runs[0].1, json!({ "prompt": "task", "runtimeMode": "auto", "delegate": true, "reply": "none" }));
}

/// task_* and the thread reads map onto get_session / wait_for_session / control_session / read_transcript
#[rt::test]
async fn tasks_and_thread_reads_map() {
    let cases = [
        ("task_status", json!({ "taskId": "k" }), "get_session", json!({ "sessionId": "k" })),
        ("task_wait", json!({ "taskId": "k", "timeoutSeconds": 60 }), "wait_for_session", json!({ "sessionId": "k", "timeoutSeconds": 60 })),
        ("task_cancel", json!({ "taskId": "k" }), "control_session", json!({ "sessionId": "k", "action": "interrupt" })),
        ("thread_interrupt", json!({ "threadId": "k" }), "control_session", json!({ "sessionId": "k", "action": "interrupt" })),
        ("thread_wait", json!({ "threadId": "k" }), "wait_for_session", json!({ "sessionId": "k" })),
        ("thread_read", json!({ "threadId": "k", "turns": 2 }), "read_transcript", json!({ "sessionId": "k", "turns": 2 })),
        ("thread_list", json!({ "limit": 5 }), "list_sessions", json!({ "limit": 5 })),
        ("thread_fork", json!({ "title": "F" }), "fork_session", json!({ "title": "F" })),
        ("thread_merge_back", json!({ "text": "done" }), "merge_back_session", json!({ "text": "done" })),
        ("agent_catalog", json!({ "agent": "codex" }), "list_agents", json!({ "agent": "codex" })),
    ];
    for (legacy, args, target, mapped) in cases {
        let (result, runs) = call(legacy, args).await;
        assert_eq!(result.is_error, None, "{legacy}");
        assert_eq!(runs, [(target.to_owned(), mapped, None)], "{legacy}");
    }
}

/// the old argument names are the only ones taken; the target's own schema refuses a bad mapped value, naming the legacy tool
#[rt::test]
async fn only_the_old_argument_names_are_taken() {
    let (unknown, _) = call("task_status", json!({ "sessionId": "k" })).await;
    assert_eq!(unknown.is_error, Some(true));
    assert!(rt::json::stringify(&unknown.structured_content).contains("INVALID_ARGUMENT"));
    let (too_long, runs) = call("thread_send", json!({ "threadId": "t2", "text": "hi", "wait": true, "timeoutSeconds": 9_999 })).await;
    assert_eq!(too_long.is_error, Some(true));
    assert!(too_long.structured_content.unwrap()["message"].as_str().unwrap().contains("thread_send"));
    assert!(runs.is_empty());
}

/// a name the catalog still serves is its own tool; an alias without its target is no alias
#[rt::test]
async fn the_catalogs_own_tool_comes_first() {
    let rig = targets();
    let own = define_tool(OrquesterTool::new(
        ToolSpec {
            name: "thread_send".into(),
            title: "legacy".into(),
            description: "d".into(),
            input: ZodRawShape::new(),
            audiences: vec![Audience::Chat],
            toolset: ToolsetId::Core,
            tier: Tier::Act.into(),
            annotations: MUTATING,
            result_kind: ToolResultKind::Json,
        },
        |_: ToolArgs, _| async { Ok(no_claim()) },
        |_: ToolArgs, _| async { Ok(ToolArgs::new()) },
    ));
    let with_own = |name: &str| if name == "thread_send" { Some(own.clone()) } else { rig.lookup(name) };
    assert!(Rc::ptr_eq(&chat_tool_by_name("thread_send", Some(&with_own)).unwrap(), &own));
    let without_target = |name: &str| if name == "send_message" { None } else { rig.lookup(name) };
    assert!(chat_tool_by_name("thread_send", Some(&without_target)).is_none());
    assert!(chat_tool_by_name("no_such_tool", Some(&|name| rig.lookup(name))).is_none());
    // The alias carries the target's group and tier: the gate judges it as the target.
    let alias = chat_tool_by_name("task_status", Some(&|name| rig.lookup(name))).unwrap();
    assert_eq!((alias.name.as_str(), alias.toolset, &alias.audiences[..]), ("task_status", ToolsetId::Core, &[Audience::Chat][..]));
    assert!(matches!(alias.tier, PerCall::Fixed(Tier::Read)));
}
