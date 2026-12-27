//! What the orchestrator's TS tests (crate `orq-agent-host-2`) leave out of a fork. They run on that crate's test kit, read in place: the kit needs this
//! crate, so it cannot be one of its dependencies.
#[path = "."]
mod agent_host {
    #[path = "."]
    pub mod orchestration {
        #[allow(dead_code, unused_imports)]
        #[path = "../../../orq-agent-host-2/src/agent_host/orchestration/testing/mod.rs"]
        pub mod testing;
    }
}
use agent_host::orchestration::testing::{ScriptedAdapterOptions, TestHost, TestHostOptions, TestThreadInput, create_scripted_adapter, create_test_host};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentAdapterId, AgentChatCommandName, DomainEvent, ThreadForkStrategy};
use rt::Error;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

fn event(host: &TestHost, thread_id: &str, id: &str, r#type: &str, payload: Value) -> DomainEvent {
    serde_json::from_value(json!({
        "seq": 0, "eventId": id, "threadId": thread_id, "type": r#type, "payload": payload,
        "occurredAt": host.clock.now_iso(), "commandId": null, "causationEventId": null, "metadata": {},
    }))
    .unwrap()
}
fn reply(host: &TestHost, thread_id: &str, turn_id: &str, id: &str, text: &str) -> DomainEvent {
    let said = json!({ "messageId": id, "role": "assistant", "text": text, "streaming": false, "turnId": turn_id });
    event(host, thread_id, &format!("e-{id}"), "thread.message-sent", said)
}
async fn say(host: &TestHost, thread_id: &str, command_id: &str, input: &str) {
    let body = json!({ "commandId": command_id, "messageId": format!("m-{command_id}"), "input": input });
    host.orchestrator.command(thread_id, AgentChatCommandName::Turn, body).await.unwrap();
    host.settle().await.unwrap();
}

/// A kept turn's words the parent wrote while the provider was asked to fork are in the transcript its refusal hands over.
#[rt::test]
async fn a_transcript_carries_what_the_parent_wrote_while_the_native_fork_was_tried() {
    let slot: Rc<RefCell<Option<(TestHost, String)>>> = Rc::default();
    let writing = slot.clone();
    let claude = create_scripted_adapter(ScriptedAdapterOptions {
        id: Some(AgentAdapterId::Claude),
        fork_conversation: Some(Rc::new(move |input| {
            let (host, turn_id) = writing.borrow().clone().unwrap();
            Box::pin(async move {
                let late = reply(&host, &input.source_thread_id, &turn_id, "late", "words that came late");
                host.orchestrator.ingestion_sink(&input.source_thread_id, vec![late]).await.unwrap();
                Err(Error::new("compacted after that turn"))
            })
        })),
        ..Default::default()
    });
    let host = create_test_host(TestHostOptions { adapters: [(AgentAdapterId::Claude, claude.clone())].into_iter().collect(), ..Default::default() });
    let parent = host.create_thread(TestThreadInput { thread_id: Some("parent".into()), ..Default::default() }).await.unwrap();
    say(&host, &parent, "c1", "first").await;
    let turn_id = claude.turn_ids.borrow().last().unwrap().clone();
    let ended = event(&host, &parent, "e-end", "thread.session-set", json!({ "session": { "status": "ready", "activeTurnId": null } }));
    host.orchestrator.ingestion_sink(&parent, vec![reply(&host, &parent, &turn_id, "one", "the reply"), ended]).await.unwrap();
    host.settle().await.unwrap();
    slot.replace(Some((host.clone(), turn_id)));

    let request = json!({
        "threadId": "child", "projectPath": "/work/project", "cwd": "/work/project", "title": "Test thread (fork)", "refId": "claude",
        "accountId": "acc1", "home": "account", "fork": { "messageId": "one" },
    });
    let forked = host.orchestrator.fork_thread(&parent, serde_json::from_value(request).unwrap()).await.unwrap();
    assert_eq!(forked.strategy, ThreadForkStrategy::Transcript);
    host.settle().await.unwrap();
    say(&host, "child", "c2", "go on").await;
    let input = claude.last_turn().unwrap().input;
    assert!(input.contains("the reply") && input.contains("words that came late"), "{input}");
    slot.replace(None);
    host.stop().await.unwrap();
}
