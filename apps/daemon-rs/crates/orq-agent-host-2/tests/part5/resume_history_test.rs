//! Port of apps/daemon/src/agent-host/orchestration/resume-history.test.ts
//!
//! E5 (a conversation already open elsewhere) and E6 (a resumed thread's timeline is empty): the two §6.1/§4.1 resume blockers the E2E run found against
//! real CLIs.
use crate::kit::{EPOCH_ISO, activities, assert_code, command, immediate, only, resume, runtime, turn};
use orq_agent_host_2::agent_host::orchestration::testing::scripted_adapter::default_scripted_capabilities;
use orq_agent_host_2::agent_host::orchestration::testing::{
    ScriptedAdapterOptions, TestHost, TestHostOptions, TestThreadInput, create_scripted_adapter, create_test_host,
};
use orq_agent_host_boxes_1::agent_host::adapter::{AgentAdapter, StopSessionOptions};
use orq_agent_host_orchestration_1::agent_host::orchestration::errors::AgentChatCommandError;
use orq_agent_host_support_1::agent_host::host_protocol::{CreateHostThreadRequest, HostThreadCreateFields};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHomeKind, AdapterCapabilities, AgentAdapterId, AgentChatCommandName, HISTORICAL_RAW_SOURCE, ProviderThreadTurnSnapshot, RuntimeEvent,
    ThreadActivityItem, ThreadActivityTone, ThreadSnapshot,
};
use rt::Error;
use serde_json::json;
use std::rc::Rc;

/// What an adapter's `project_history` is expected to produce (§4.1).
fn history_events(thread_id: &str, snapshot: &ThreadSnapshot) -> Vec<RuntimeEvent> {
    let mut out = vec![];
    let raw = json!({ "source": HISTORICAL_RAW_SOURCE, "payload": null });
    for turn in &snapshot.turns {
        let id = &turn.id;
        out.push(runtime(json!({
            "eventId": format!("h-{id}-start"), "threadId": thread_id, "createdAt": EPOCH_ISO, "turnId": id, "type": "turn.started", "payload": {}, "raw": raw
        })));
        for (index, item) in turn.items.iter().enumerate() {
            let item_type = if item["role"] == "user" { "user_message" } else { "assistant_message" };
            out.push(runtime(json!({
                "eventId": format!("h-{id}-{index}"), "threadId": thread_id, "createdAt": EPOCH_ISO, "turnId": id, "itemId": format!("h-{id}-{index}"),
                "type": "item.completed",
                "payload": { "itemType": item_type, "status": "completed", "title": item["text"], "detail": item["text"] },
                "raw": raw
            })));
        }
        out.push(runtime(json!({
            "eventId": format!("h-{id}-end"), "threadId": thread_id, "createdAt": EPOCH_ISO, "turnId": id, "type": "turn.completed",
            "payload": { "state": "completed", "tokenUsage": { "usageStatus": "unavailable" } }, "raw": raw
        })));
    }
    out
}

fn snapshot() -> ThreadSnapshot {
    ThreadSnapshot {
        thread_id: "thread-1".to_owned(),
        turns: vec![ProviderThreadTurnSnapshot {
            id: "old-turn-1".to_owned(),
            items: vec![json!({ "role": "user", "text": "remember the token SWORDFISH" }), json!({ "role": "assistant", "text": "noted" })],
        }],
    }
}

/// The first `runtime.warning` row.
fn warning(host: &TestHost, thread_id: &str) -> Option<Rc<ThreadActivityItem>> {
    activities(&host.store, thread_id).into_iter().find(|row| row.activity_kind == "runtime.warning")
}

/// The first `runtime.warning` row whose tone is `info`.
fn info_warning(host: &TestHost, thread_id: &str) -> Option<Rc<ThreadActivityItem>> {
    let rows = activities(&host.store, thread_id);
    rows.into_iter().find(|row| row.activity_kind == "runtime.warning" && row.tone == ThreadActivityTone::Info)
}

// E6: a resumed thread replays the provider's own history

/// "says so in the timeline when the resumed session cannot open at all"
#[rt::test]
async fn says_so_when_the_resumed_session_cannot_open() {
    let grok = create_scripted_adapter(ScriptedAdapterOptions {
        id: Some(AgentAdapterId::Grok),
        fail_start_session: Some(Error::new("session/load: Authentication required")),
        ..Default::default()
    });
    let host = create_test_host(TestHostOptions { adapters: only(&grok), ..Default::default() });
    let input = TestThreadInput { ref_id: Some("grok".to_owned()), resume: resume("conv-auth"), ..Default::default() };
    let thread_id = host.create_thread(input).await.unwrap();
    host.settle().await.unwrap();

    let notice = info_warning(&host, &thread_id).expect("a signed-out account is not an empty conversation");
    assert!(rt::json::stringify(&notice.payload).contains("Authentication required"), "{}", notice.payload);
    host.stop().await.unwrap();
}

/// "says so in the timeline when the replay comes back empty"
#[rt::test]
async fn says_so_when_the_replay_comes_back_empty() {
    let claude = create_scripted_adapter(ScriptedAdapterOptions {
        id: Some(AgentAdapterId::Claude),
        history: Some(ThreadSnapshot { thread_id: "thread-1".to_owned(), turns: vec![] }),
        project_history: Some(Rc::new(|_| Ok(vec![]))),
        ..Default::default()
    });
    let host = create_test_host(TestHostOptions { adapters: only(&claude), ..Default::default() });
    let thread_id = host.create_thread(TestThreadInput { resume: resume("conv-empty"), ..Default::default() }).await.unwrap();
    host.settle().await.unwrap();

    assert!(info_warning(&host, &thread_id).is_some(), "an empty replay is explained, not left as an empty thread");
    host.stop().await.unwrap();
}

/// "says so in the timeline when the adapter cannot replay history"
#[rt::test]
async fn says_so_when_the_adapter_cannot_replay_history() {
    let grok = create_scripted_adapter(ScriptedAdapterOptions { id: Some(AgentAdapterId::Grok), ..Default::default() });
    let host = create_test_host(TestHostOptions { adapters: only(&grok), ..Default::default() });
    let input = TestThreadInput { ref_id: Some("grok".to_owned()), resume: resume("conv-2"), ..Default::default() };
    let thread_id = host.create_thread(input).await.unwrap();
    turn(&host, &thread_id, "hi").await;

    let notice = warning(&host, &thread_id).expect("an empty timeline must be explained, not just empty");
    assert_eq!(notice.tone, ThreadActivityTone::Info);
    host.stop().await.unwrap();
}

/// "does not replay history into a thread that already has one"
#[rt::test]
async fn does_not_replay_history_twice() {
    let claude = create_scripted_adapter(ScriptedAdapterOptions {
        id: Some(AgentAdapterId::Claude),
        history: Some(snapshot()),
        project_history: Some(Rc::new(|snapshot| Ok(history_events("thread-1", snapshot)))),
        ..Default::default()
    });
    let host = create_test_host(TestHostOptions { adapters: only(&claude), ..Default::default() });
    let thread_id = host.create_thread(TestThreadInput { resume: resume("conv-3"), ..Default::default() }).await.unwrap();
    // A turn of its own first: the thread now has items.
    turn(&host, &thread_id, "first").await;
    let projected_user_rows = || {
        let ingested = host.ingestion.ingested.borrow();
        let is_the_prompt = |event: &serde_json::Value| {
            event["raw"]["source"] == HISTORICAL_RAW_SOURCE
                && event["type"] == "item.completed"
                && event["payload"]["itemType"] == "user_message"
                && event["payload"]["detail"] == "remember the token SWORDFISH"
        };
        ingested.iter().filter(|event| is_the_prompt(&rt::json::to_value(&***event))).count()
    };
    assert_eq!(projected_user_rows(), 1, "the provider history reached ingestion");

    // A restart re-enters `start_session` with the same cursor.
    claude.stop_session(&thread_id, StopSessionOptions::default()).await.unwrap();
    turn(&host, &thread_id, "second").await;

    assert_eq!(projected_user_rows(), 1, "existing history is not replayed a second time");
    host.stop().await.unwrap();
}

// E5: a conversation already open elsewhere is never silently forked

/// A second thread resuming `conversation_id`.
fn second(thread_id: &str, conversation_id: &str) -> CreateHostThreadRequest {
    CreateHostThreadRequest {
        fields: HostThreadCreateFields {
            thread_id: thread_id.to_owned(),
            project_path: "/work/project".to_owned(),
            cwd: "/work/project".to_owned(),
            title: "Second".to_owned(),
            ref_id: "claude".to_owned(),
            account_id: "acc1".to_owned(),
            home: Some(AccountHomeKind::Account),
            model_selection: Some(json!({ "model": "test-model" })),
            runtime_mode: Some(json!("approval-required")),
            resume: resume(conversation_id),
            ..Default::default()
        },
        ..Default::default()
    }
}

/// `owner` announces the provider conversation it holds.
async fn announce(host: &TestHost, owner: &str, conversation_id: &str) {
    host.adapter.emit(runtime(json!({
        "eventId": "ts", "threadId": owner, "createdAt": host.clock.now_iso(), "type": "thread.started",
        "payload": { "providerThreadId": conversation_id }
    })));
    immediate().await;
}

/// "refuses the resume and names the tab that owns it"
#[rt::test]
async fn refuses_the_resume_and_names_the_tab_that_owns_it() {
    let host = create_test_host(TestHostOptions::default());
    let owner = host.create_thread(TestThreadInput { thread_id: Some("owner-1".to_owned()), ..Default::default() }).await.unwrap();
    turn(&host, &owner, "go").await;

    let consumed = host.orchestrator.consume(host.adapter.clone());
    announce(&host, &owner, "conv-shared").await;

    let refused = assert_code(host.orchestrator.create_thread(second("second-1", "conv-shared")).await, "COMMAND_REJECTED");
    let detail = refused.downcast_ref::<AgentChatCommandError>().unwrap().detail.clone().unwrap();
    assert_eq!(detail["code"], "RESUME_UNAVAILABLE");
    assert_eq!(detail["ownerThreadId"], json!(owner));

    host.adapter.close();
    consumed.await;
    host.stop().await.unwrap();
}

/// "allows it once the owning session is gone"
#[rt::test]
async fn allows_it_once_the_owning_session_is_gone() {
    let host = create_test_host(TestHostOptions::default());
    let owner = host.create_thread(TestThreadInput { thread_id: Some("owner-2".to_owned()), ..Default::default() }).await.unwrap();
    turn(&host, &owner, "go").await;
    let consumed = host.orchestrator.consume(host.adapter.clone());
    announce(&host, &owner, "conv-free").await;

    command(&host, &owner, AgentChatCommandName::SessionStop, json!({})).await.unwrap();
    host.settle().await.unwrap();

    let head = host.orchestrator.create_thread(second("second-2", "conv-free")).await.unwrap();
    assert_eq!(head.id, "second-2");

    host.adapter.close();
    consumed.await;
    host.stop().await.unwrap();
}

/// "forks instead of refusing where the adapter declares it"
#[rt::test]
async fn forks_where_the_adapter_declares_it() {
    let claude = create_scripted_adapter(ScriptedAdapterOptions {
        id: Some(AgentAdapterId::Claude),
        capabilities: Some(AdapterCapabilities { supports_session_fork: Some(true), ..default_scripted_capabilities() }),
        ..Default::default()
    });
    let host = create_test_host(TestHostOptions { adapters: only(&claude), ..Default::default() });
    let owner = host.create_thread(TestThreadInput { thread_id: Some("owner-3".to_owned()), ..Default::default() }).await.unwrap();
    turn(&host, &owner, "go").await;
    let consumed = host.orchestrator.consume(claude.clone());
    announce(&host, &owner, "conv-forkable").await;

    let head = host.orchestrator.create_thread(second("second-3", "conv-forkable")).await.unwrap();
    assert_eq!(head.id, "second-3", "a forkable provider may share a conversation");

    claude.close();
    consumed.await;
    host.stop().await.unwrap();
}
