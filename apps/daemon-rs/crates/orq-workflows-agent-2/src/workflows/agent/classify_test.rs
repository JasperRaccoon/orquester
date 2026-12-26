//! What TS's suites leave uncovered of classify.ts.
use super::*;
use serde_json::json;

const T0: &str = "2026-11-14T06:00:00.000Z";

fn snapshot(session: Value, turns: Value, items: Value) -> ThreadSnapshotPayload {
    json::from_value(json!({
        "head": { "adapter": "claude", "runtimeMode": "full-access", "session": session }, "turns": turns, "items": items,
        "pending": { "approvals": [], "userInputs": [] },
    }))
    .unwrap()
}

fn error_row(id: &str, payload: Value) -> Value {
    json!({ "kind": "activity", "id": id, "tone": "error", "activityKind": "runtime.error", "summary": "the row", "payload": payload, "createdAt": T0 })
}

fn baseline(last_item_id: Option<&str>) -> AgentBaseline {
    AgentBaseline { last_item_id: last_item_id.map(Into::into), at: T0.into(), ..Default::default() }
}

/// The persisted JSON: a chat with no turn yet has the summary's turn baseline, with its `errored`; one with a turn has the thread's.
#[test]
fn a_baseline_is_persisted_as_ts_writes_it() {
    let summary: SessionSummary = json::from_value(json!({ "id": "s1", "chatSessionStatus": "ready", "latestTurn": null })).unwrap();
    let fresh = snapshot(json!({ "status": "ready", "activeTurnId": null }), json!([]), json!([]));
    let written = |snap| json::stringify(&json::to_value(&take_baseline(Some(&summary), snap, Date::parse(T0))));
    let expected = format!(
        r#"{{"turn":{{"turnId":null,"completedAt":null,"running":false,"errored":false}},"lastItemId":null,"at":"{T0}","sessionStatus":"ready"}}"#
    );
    assert_eq!(written(Some(&fresh)), expected);
    assert_eq!(written(None), expected);

    let settled = json!([{ "turnId": "t1", "state": "completed", "completedAt": T0 }]);
    let seen = snapshot(json!({ "status": "error", "activeTurnId": null }), settled, json!([error_row("i1", Value::Null)]));
    let text = written(Some(&seen));
    let expected = format!(
        r#"{{"turn":{{"turnId":"t1","completedAt":"{T0}","running":false}},"lastItemId":"i1","at":"{T0}","sessionStatus":"error"}}"#
    );
    assert_eq!(text, expected);
    assert_eq!(parse_baseline(&json::parse(&text).unwrap()), Some(take_baseline(Some(&summary), Some(&seen), Date::parse(T0))));
}

#[test]
fn only_a_baseline_with_a_turn_and_a_time_reads() {
    for value in [json!(null), json!("x"), json!([]), json!({}), json!({ "turn": null, "at": T0 }), json!({ "turn": {}, "at": 5 })] {
        assert_eq!(parse_baseline(&value), None, "{value}");
    }
    let odd = json!({ "turn": { "turnId": 7, "running": "yes", "errored": true }, "lastItemId": 1, "at": T0, "sessionStatus": null });
    assert_eq!(parse_baseline(&odd), Some(baseline(None)));
}

/// The session's `lastError`, then the turn's error, then the newest error row after the baseline, each only when not blank.
#[test]
fn an_agent_error_is_told_in_the_hosts_own_words() {
    let message = |last_error: &str, turn_error: &str, state: &str, items: Value| {
        let session = json!({ "status": "error", "activeTurnId": null, "lastError": last_error });
        let turns = json!([{ "turnId": "t1", "state": state, "errorMessage": turn_error }]);
        agent_error_message(Some(&snapshot(session, turns, items)), &baseline(Some("i1")))
    };
    let rows = json!([error_row("i1", json!({ "message": "before" })), error_row("i2", json!({ "message": " after\n" }))]);
    assert_eq!(message(" session ", "turn", "failed", rows.clone()), "session");
    assert_eq!(message(" ", " turn ", "failed", rows.clone()), "turn");
    assert_eq!(message("", "", "failed", rows), "after");
    assert_eq!(message("", "", "failed", json!([error_row("i1", Value::Null), error_row("i2", json!({ "message": "  " }))])), "the row");
    assert_eq!(message("", "", "interrupted", json!([error_row("i1", Value::Null)])), "The agent's turn was interrupted.");
    assert_eq!(message("", "", "failed", json!([])), "The agent's turn failed.");
    assert_eq!(agent_error_message(None, &baseline(None)), "The agent's turn failed.");
}

/// The 160 and the 157 are UTF-16 units.
#[test]
fn a_long_activity_line_is_clipped() {
    let line = |text: String| {
        let message = json!({ "kind": "message", "id": "m1", "role": "assistant", "text": format!("\n  {text}  \nmore"), "createdAt": T0 });
        activity_line(&snapshot(json!({ "status": "running" }), json!([]), json!([message])))
    };
    assert_eq!(line("é".repeat(160)), Some("é".repeat(160)));
    assert_eq!(line("é".repeat(161)), Some(format!("{}…", "é".repeat(157))));
    assert_eq!(line("😀".repeat(80)), Some("😀".repeat(80)));
}
