//! Odd frames, which protocol.ts only casts: what its guards let through reads, whatever else is in the frame.
use super::*;
use serde_json::json;

fn handled(kind: &str, properties: Value) -> Option<OpenCodeHandledEvent> {
    as_handled_event(&as_raw_event(&json!({ "type": kind, "properties": properties }))?)
}

#[test]
fn an_odd_member_of_a_permission_costs_only_itself() {
    let asked = json!({ "id": "per_1", "sessionID": "ses_1", "permission": "bash", "patterns": ["a", 1], "always": ["echo *", null, "ls *"], "tool": 3 });
    let Some(OpenCodeHandledEvent::PermissionAsked(request)) = handled("permission.asked", asked) else { panic!("not handled") };
    assert_eq!(request.patterns, ["a"]);
    assert_eq!(request.always.as_deref(), Some(&["echo *".to_owned(), "ls *".to_owned()][..]));
    assert_eq!(request.tool, None);
}

#[test]
fn a_frame_without_what_its_type_needs_is_not_handled() {
    for (kind, properties) in [
        ("session.created", json!({ "info": { "id": 5 } })),
        ("session.idle", json!({})),
        ("session.status", json!({ "sessionID": "s", "status": "busy" })),
        ("message.updated", json!({ "info": { "id": "m", "role": "system" } })),
        ("message.part.updated", json!({ "part": { "id": "p", "type": "text" } })),
        ("message.part.delta", json!({ "messageID": "m", "partID": "p", "field": "text" })),
        ("permission.asked", json!({ "id": "per", "permission": "bash" })),
        ("question.asked", json!({ "id": "q", "questions": {} })),
        ("todo.updated", json!({ "todos": [] })),
        ("session.error", json!([])),
        ("server.heartbeat", json!({})),
    ] {
        assert_eq!(handled(kind, properties), None, "{kind}");
    }
}
