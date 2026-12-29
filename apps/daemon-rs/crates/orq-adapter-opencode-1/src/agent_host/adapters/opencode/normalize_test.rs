//! What the captures never hold: a count no sum can hold, a field of another type.
use super::*;
use orq_adapter_codex_3::agent_host::adapters::opencode::protocol::as_raw_event;
use orq_adapter_codex_3::agent_host::adapters::opencode::state::{CreateSessionStateInput, create_session_state};
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use serde_json::json;

/// absurd token counts stop at the end of the range instead of failing the frame
#[test]
fn absurd_token_counts_keep_the_meter() {
    let mut state = create_session_state(CreateSessionStateInput {
        thread_id: "thread-1".to_owned(),
        open_code_session_id: "ses_1".to_owned(),
        directory: "/repo".to_owned(),
        runtime_mode: RuntimeMode::ApprovalRequired,
        context_max_tokens: None,
    });
    open_turn(&mut state, "turn-1");
    let ctx = NormalizeContext { event_id: Rc::new(|| "evt".to_owned()), now_iso: Rc::new(|| "2026-09-21T00:00:00.000Z".to_owned()) };
    let mut fold = |kind: &str, properties: Value| {
        let raw = as_raw_event(&json!({ "id": "e", "type": kind, "properties": properties })).unwrap();
        normalize_open_code_event(&mut state, &raw, &ctx).events
    };
    fold("message.updated", json!({ "sessionID": "ses_1", "info": { "id": "msg_1", "sessionID": "ses_1", "role": "assistant", "parentID": "msg_0" } }));
    let mut last = vec![];
    for id in ["prt_1", "prt_2"] {
        let tokens = json!({ "total": i64::MAX, "input": 1, "output": 1, "reasoning": 0, "cache": { "read": 0, "write": 0 } });
        let part = json!({ "id": id, "messageID": "msg_1", "sessionID": "ses_1", "type": "step-finish", "reason": "stop", "tokens": tokens, "cost": 0 });
        last = fold("message.part.updated", json!({ "sessionID": "ses_1", "part": part }));
    }
    assert!(last.iter().any(|event| matches!(&event.body, RuntimeEventBody::ThreadTokenUsageUpdated(_))), "{last:?}");
}

/// "a field of another type is read as a missing one, and no frame fails the stream"
#[test]
fn a_field_of_another_type_is_read_as_a_missing_one() {
    let mut state = create_session_state(CreateSessionStateInput {
        thread_id: "thread-1".to_owned(),
        open_code_session_id: "ses_1".to_owned(),
        directory: "/repo".to_owned(),
        runtime_mode: RuntimeMode::ApprovalRequired,
        context_max_tokens: None,
    });
    open_turn(&mut state, "turn-1");
    let ctx = NormalizeContext { event_id: Rc::new(|| "evt".to_owned()), now_iso: Rc::new(|| "2026-09-21T00:00:00.000Z".to_owned()) };
    let mut fold = |kind: &str, mut properties: Value| {
        properties["sessionID"] = "ses_1".into();
        let raw = as_raw_event(&json!({ "type": kind, "properties": properties })).unwrap();
        let events = normalize_open_code_event(&mut state, &raw, &ctx).events;
        events.iter().map(rt::json::to_value).collect::<Vec<Value>>()
    };
    let part = |mut fields: Value| {
        for (key, id) in [("id", "prt_1"), ("messageID", "msg_1"), ("sessionID", "ses_1")] {
            fields[key] = id.into();
        }
        json!({ "part": fields })
    };
    fold("message.updated", json!({ "info": { "id": "msg_1", "role": "assistant", "parentID": "msg_0" } }));

    assert!(fold("message.part.updated", part(json!({ "type": "text", "text": 5 }))).is_empty());
    let said = fold("message.part.updated", part(json!({ "type": "text", "text": "Hi", "time": [7] })));
    assert_eq!(said.iter().map(|event| &event["createdAt"]).collect::<Vec<_>>(), ["2026-09-21T00:00:00.000Z"]);
    let used = fold("message.part.updated", part(json!({ "type": "step-finish", "tokens": { "input": "x", "output": 5 } })));
    assert_eq!(used.iter().map(|event| &event["type"]).collect::<Vec<_>>(), ["thread.token-usage.updated"]);
    let odd = json!({ "status": "completed", "title": 5, "output": { "a": 1 }, "input": 0, "time": [7] });
    let rows = fold("message.part.updated", part(json!({ "type": "tool", "tool": "bash", "callID": "call_1", "state": odd })));
    let row = rows.iter().find(|event| event["type"] == "item.completed").unwrap();
    assert_eq!(row["createdAt"], "2026-09-21T00:00:00.000Z");
    let row = &row["payload"];
    assert_eq!((&row["title"], row.get("detail")), (&json!("bash"), None));
    assert_eq!(row["data"]["state"], odd, "the row's state is the one that came");

    let plan = fold("todo.updated", json!({ "todos": ["x", { "content": 5, "status": "completed" }] }));
    assert_eq!(plan[0]["payload"]["plan"], json!([{ "step": "Task", "status": "completed" }]));
    let asked = json!({ "id": "per_1", "permission": "bash", "patterns": [null, "ls"], "always": 5, "metadata": "x", "tool": { "messageID": "m", "later": 1 } });
    let ask = &fold("permission.asked", asked)[0]["payload"];
    assert_eq!((&ask["detail"], &ask["args"]["tool"]), (&json!("ls"), &json!({ "messageID": "m", "callID": "", "later": 1 })));
    let questions = json!([null, { "question": "Which?", "options": [{ "label": "A" }, 3] }]);
    let asked = fold("question.asked", json!({ "id": "que_1", "questions": questions }));
    let asked = asked[0]["payload"]["questions"].as_array().unwrap();
    assert_eq!((asked.len(), &asked[0]["question"], &asked[0]["options"][0]["label"]), (1, &json!("Which?"), &json!("A")));
    assert_eq!(asked[0]["options"].as_array().unwrap().len(), 1);
}
