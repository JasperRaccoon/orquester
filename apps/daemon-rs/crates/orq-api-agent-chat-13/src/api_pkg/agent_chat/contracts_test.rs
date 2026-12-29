//! Port of packages/api/src/agent-chat/contracts.test.ts
//!
//! Public route encoding, output-window validation and provider task classification.
use super::*;
use serde_json::{Value, json};

/// route builders produce the paths and encode their segments
#[test]
fn route_builders_produce_the_paths_and_encode_their_segments() {
    use agent_chat_routes as routes;
    assert_eq!(routes::turn("s1"), "/api/sessions/s1/turn");
    assert_eq!(routes::account("a/b"), "/api/sessions/a%2Fb/account");
    assert_eq!(routes::profile("a/b"), "/api/sessions/a%2Fb/profile");
    assert_eq!(routes::session_stop("s1"), "/api/sessions/s1/session/stop");
    assert_eq!(routes::events("s1"), "/api/sessions/s1/events");
    assert_eq!(routes::turn_diff("s1", 7), "/api/sessions/s1/turns/7/diff");
    assert_eq!(routes::item("s1", "a/b"), "/api/sessions/s1/items/a%2Fb");
    // A tool call's streamed output hangs off its item: the id stays one encoded segment.
    assert_eq!(routes::item_output("s1", "bgshell:t/1"), "/api/sessions/s1/items/bgshell%3At%2F1/output");
    assert_eq!(routes::PROVIDERS, "/api/agent/providers");
    assert_eq!(routes::HOST_STOP, "/api/agent-host/stop");
    assert_eq!(routes::reply_subscription_release("t 1", "s/1"), "/api/sessions/t%201/reply-subscriptions/s%2F1/release");

    let command = |name: &str| agent_chat_command_path("s1", AgentChatCommandName::from_name(name).unwrap());
    assert_eq!(command("session/stop"), "/api/sessions/s1/session/stop");
    assert_eq!(command("task/stop"), "/api/sessions/s1/task/stop");
    assert_eq!(command("background"), "/api/sessions/s1/background");
}

/// isThreadItemOutputWindow accepts one window of a join, and never the whole join a host that ignores the query answers
#[test]
fn is_thread_item_output_window_accepts_one_window_never_the_whole_join() {
    let window = json!({"toolUseId": "bgshell:task-1", "offset": 4, "text": "two\n", "totalBytes": 12, "nextOffset": 8, "complete": false, "truncated": false});
    let with = |base: &Value, fields: Value| {
        let mut next = base.clone();
        rt::json::spread(next.as_object_mut().unwrap(), &fields);
        next
    };
    let without = |key: &str| {
        let mut next = window.clone();
        rt::json::delete(next.as_object_mut().unwrap(), key);
        next
    };
    assert!(is_thread_item_output_window(&window));
    // The last window has no nextOffset; a join that streamed nothing is an empty window at 0.
    let last = without("nextOffset");
    assert!(is_thread_item_output_window(&last));
    assert!(is_thread_item_output_window(&with(&last, json!({"offset": 0, "text": "", "totalBytes": 0}))));
    // The legacy body: the whole join as `output`, no window.
    assert!(!is_thread_item_output_window(
        &json!({"toolUseId": "bgshell:task-1", "output": "one\ntwo\n", "complete": false, "truncated": false})
    ));
    // Anything that is not exactly the shape.
    for broken in [
        Value::Null,
        json!("one\n"),
        json!([window]),
        with(&window, json!({"text": 7})),
        without("toolUseId"),
        with(&window, json!({"offset": -1})),
        with(&window, json!({"offset": 1.5})),
        with(&window, json!({"offset": "4"})),
        with(&window, json!({"totalBytes": rt::num::MAX_SAFE_INTEGER + 2})),
        with(&window, json!({"nextOffset": null})),
        with(&window, json!({"nextOffset": "8"})),
        with(&window, json!({"complete": "false"})),
        without("truncated"),
    ] {
        assert!(!is_thread_item_output_window(&broken), "{broken}");
    }
}

/// classifyTaskAgentKind is a denylist, and nesting flips it
#[test]
fn classify_task_agent_kind_is_a_denylist_and_nesting_flips_it() {
    let classify = |task_type, agent_id| classify_task_agent_kind(ClassifyTaskAgentKindInput { task_type, agent_id });
    assert_eq!(classify(Some("subagent"), None), TaskAgentKind::Agent);
    assert_eq!(classify(Some("local_agent"), None), TaskAgentKind::Agent, "drifted names pass");
    assert_eq!(classify(Some("shell"), None), TaskAgentKind::Background);
    assert_eq!(classify(Some("plan"), None), TaskAgentKind::Background);
    // A provider's scheduled prompt and its autonomous goal run nothing of their own: their fires, turns and subagents are the
    // work (Grok fixtures 29, 30).
    assert_eq!(classify(Some("scheduled"), None), TaskAgentKind::Background);
    assert_eq!(classify(Some("goal"), None), TaskAgentKind::Background);
    // Launched from inside a subagent: background unless itself agent-flavoured.
    assert_eq!(classify(Some("shell"), Some("a1")), TaskAgentKind::Background);
    assert_eq!(classify(Some("subagent"), Some("a1")), TaskAgentKind::Agent);
    assert_eq!(classify(None, Some("a1")), TaskAgentKind::Background);
    assert_eq!(classify(None, None), TaskAgentKind::Agent);
}

/// a scheduled prompt's preview is cut before an emoji, never through it
#[test]
fn a_scheduled_prompts_preview_is_cut_before_an_emoji() {
    let prompt: ScheduledPrompt = serde_json::from_value(json!({ "id": "p", "input": format!("{}🙂 more text", "x".repeat(279)) })).unwrap();
    assert_eq!(scheduled_prompt_view(&prompt).preview, "x".repeat(279));
}
