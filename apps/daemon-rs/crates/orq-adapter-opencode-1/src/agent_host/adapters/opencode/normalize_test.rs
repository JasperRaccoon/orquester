//! What the captures never hold: a count no sum can hold.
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
