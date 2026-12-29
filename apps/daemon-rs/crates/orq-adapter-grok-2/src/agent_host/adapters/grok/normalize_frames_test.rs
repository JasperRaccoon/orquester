//! Odd frames: an odd or missing field costs that field and never the frame.
use super::*;
use orq_adapter_grok_1::agent_host::adapters::grok::plan::PlanPathHost;
use serde_json::json;

fn normalizer() -> GrokNormalizer {
    let n = Rc::new(Cell::new(0));
    let next = move || {
        n.set(n.get() + 1);
        n.get()
    };
    let uuids = next.clone();
    let deps = GrokNormalizerDeps {
        thread_id: "t1".to_owned(),
        stamp: Rc::new(move || GrokEventStamp { event_id: format!("e{}", next()), created_at: "2026-09-24T09:00:00.000Z".to_owned() }),
        uuid: Rc::new(move || format!("u{}", uuids())),
        active_turn_id: Rc::new(|| Some("turn-1".to_owned())),
        plan_host: PlanPathHost { platform: "linux".to_owned(), ..Default::default() },
        launch_nonce: "launch-1".to_owned(),
        known_goal: None,
        now: None,
        debug: None,
    };
    GrokNormalizer::new(deps, "session-1")
}

fn acp(normalizer: &GrokNormalizer, session: &str, update: Value) -> Vec<Value> {
    let events = normalizer.handle_session_update(&json!({ "sessionId": session, "update": update }));
    events.iter().map(json::to_value).collect()
}

fn xai(normalizer: &GrokNormalizer, session: &str, update: Value) -> Vec<Value> {
    let params = json!({ "sessionId": session, "update": update });
    normalizer.handle_xai_notification("_x.ai/session_notification", &params).iter().map(json::to_value).collect()
}

fn types(events: &[Value]) -> Vec<&str> {
    events.iter().map(|event| json::get_str(event, &["type"]).unwrap_or_default()).collect()
}

#[test]
fn a_command_whose_input_names_no_hint_has_no_input() {
    let n = normalizer();
    let commands = json!([
        { "name": "plain", "description": "  ", "input": null },
        { "name": "hinted", "description": "Loops", "input": { "hint": "<every>" } },
        { "name": "blank", "description": "Blank", "input": { "hint": "" } },
        { "name": "odd", "description": "Odd", "input": { "schema": {} } },
    ]);
    assert_eq!(acp(&n, "session-1", json!({ "sessionUpdate": "available_commands_update", "availableCommands": commands })), [] as [Value; 0]);
    let expected = json!([
        { "name": "plain" },
        { "name": "hinted", "description": "Loops", "input": { "hint": "<every>" } },
        { "name": "blank", "description": "Blank", "input": { "hint": "" } },
        { "name": "odd", "description": "Odd" },
    ]);
    assert_eq!(json::to_value(&n.slash_commands()), expected);
}

#[test]
fn the_compaction_mark_of_a_huge_window_is_a_number() {
    let n = normalizer();
    n.auto_compact_percent.set(Some(80));
    assert_eq!(n.token_usage_payload(10, Some(1_000_001)).auto_compact_at_tokens, Some(800_001));
    assert!(n.token_usage_payload(10, Some(i64::MAX)).auto_compact_at_tokens.is_some_and(|mark| mark > 0));
}

/// "an odd field costs itself and never the frame"
#[test]
fn an_odd_field_costs_itself_and_never_the_frame() {
    let n = normalizer();
    n.begin_turn();
    let call = json!({
        "sessionUpdate": "tool_call", "toolCallId": "c1", "title": 7, "kind": { "odd": true }, "status": "reticulating",
        "rawInput": { "command": "echo hi" }, "content": "text", "locations": "here", "_meta": 3,
    });
    let events = acp(&n, "session-1", call);
    assert_eq!(types(&events), ["item.started"]);
    let payload = &events[0]["payload"];
    // A status nobody knows is on no row, as TS's table answers `undefined` for it.
    assert_eq!(payload.get("status"), None);
    assert_eq!(payload["detail"], "echo hi");
    assert_eq!(payload["data"]["locations"], "here");

    let chunk = json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "Hi", "annotations": 4 }, "messageId": 9 });
    assert_eq!(types(&acp(&n, "session-1", chunk)), ["item.started", "content.delta"]);

    let odd = json!({ "sessionUpdate": "tool_call", "toolCallId": "c2", "status": { "odd": true }, "rawInput": { "command": "echo hi" } });
    assert_eq!(acp(&n, "session-1", odd).last().unwrap()["payload"]["status"], "inProgress");
    assert_eq!(acp(&n, "session-1", json!({ "sessionUpdate": "session_info_update", "title": ["x"] })), [] as [Value; 0]);
    let numbered = json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": 0, "text": "Hi" } });
    assert_eq!(acp(&n, "session-1", numbered), [] as [Value; 0]);
    let commands = json!([3, { "name": "loop", "input": { "hint": 4 } }]);
    acp(&n, "session-1", json!({ "sessionUpdate": "available_commands_update", "availableCommands": commands }));
    assert_eq!(json::to_value(&n.slash_commands()), json!([{ "name": "loop" }]));
    let hook = json!({ "sessionUpdate": "hook_execution", "event_name": 5, "runs": [null, { "status": { "status": "success" } }] });
    let events = xai(&n, "session-1", hook);
    assert_eq!((types(&events), &events[0]["payload"]["outcome"]), (vec!["hook.completed"], &json!("success")));
}

/// "an update whose name is no name is the unmapped warning, whatever number it is"
#[test]
fn an_update_without_a_name_is_the_unmapped_warning() {
    let n = normalizer();
    for update in [json!({ "sessionUpdate": 3, "toolCallId": "c1", "title": "x" }), json!({}), Value::Null] {
        let events = acp(&n, "session-1", update);
        assert_eq!(types(&events), ["runtime.warning"]);
        assert_eq!(events[0]["payload"]["message"], "grok: unmapped ACP session/update variant");
    }
}

/// "a warning about an unknown event never carries the secrets the event holds"
#[test]
fn a_warning_never_carries_the_events_secrets() {
    let update = json!({ "sessionUpdate": { "env": { "PLAIN": "orq-secret-1" } }, "token": "orq-secret-2" });
    let events = acp(&normalizer(), "session-1", update);
    let expected = json!({
        "message": "grok: unmapped ACP session/update variant",
        "detail": { "sessionUpdate": { "env": { "PLAIN": "[redacted]" } } },
    });
    assert_eq!(events[0]["payload"], expected);
}

/// The CLI's own spawns name no call: each is an agent of its own, and its session's frames are its rows, whatever case the id comes in.
#[test]
fn a_child_sessions_frames_are_its_agents_rows_until_its_run_ends() {
    let n = normalizer();
    n.begin_turn();
    let spawned = json!({ "sessionUpdate": "subagent_spawned", "subagent_id": "AB-1", "description": "Skeptic" });
    assert_eq!(types(&xai(&n, "session-1", spawned)), ["task.started"]);
    let say = |text: &str| json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text } });
    let events = acp(&n, "ab-1", say("Looking"));
    assert_eq!(types(&events), ["item.started", "content.delta"]);
    assert!(events.iter().all(|event| event["agentId"] == "AB-1" && event["turnId"] == "turn-1"));
    let shell = json!({ "sessionUpdate": "task_backgrounded", "task_id": "s1", "command": "serve", "tool_call_id": "c1", "pid": 42 });
    let events = xai(&n, "ab-1", shell);
    assert_eq!(events[0]["payload"]["agentId"], "AB-1");
    assert_eq!(n.background_task_run("s1"), BackgroundTaskRun::Running { pid: Some(42) });

    // Its words close first, then the shell it left running names itself, then the run ends.
    let finished = json!({ "sessionUpdate": "subagent_finished", "subagent_id": "ab-1", "status": "completed", "output": "Fine", "tokens_used": 9 });
    let events = xai(&n, "session-1", finished.clone());
    assert_eq!(types(&events), ["item.completed", "task.progress", "task.completed"]);
    assert_eq!(events[1]["payload"]["agentId"], "s1");
    assert_eq!(events[2]["payload"]["summary"], "Fine");
    assert_eq!(events[2]["payload"]["usage"]["totalTokens"], 9);
    assert_eq!(xai(&n, "session-1", finished), [] as [Value; 0], "the CLI's end is written once");
}
