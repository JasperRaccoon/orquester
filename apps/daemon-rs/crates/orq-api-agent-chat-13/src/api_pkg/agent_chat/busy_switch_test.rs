//! Tests of busy_switch.rs the TS suite does not have.
use super::*;
use rt::json::{from_value, parse, stringify};
use serde_json::json;

/// Another daemon's summary is only cast in TS: a step or goal this build does not know, or a missing field, keeps the fence.
#[test]
fn a_switch_off_the_wire_survives_missing_and_odd_fields() {
    let read = |value| from_value::<ChatBusySwitchState>(value).unwrap();
    let newer = json!({
        "commandId": "sw-1", "fromAccountId": null, "toAccountId": "acc2", "startedAt": 7, "step": "verifying", "goal": "orbiting", "more": [1]
    });
    assert_eq!(read(newer), ChatBusySwitchState { command_id: "sw-1".into(), to_account_id: "acc2".into(), ..Default::default() });
    assert_eq!(read(json!({})), ChatBusySwitchState::default());
}

/// What a client reads: every key, in the TS order, `goal` null rather than absent.
#[test]
fn a_switch_is_written_whole_in_the_ts_key_order() {
    let text = r#"{"commandId":"sw-1","fromAccountId":"","toAccountId":"acc2","startedAt":"2026-11-14T00:00:00.000Z","step":"settling","goal":null}"#;
    let state: ChatBusySwitchState = from_value(parse(text).unwrap()).unwrap();
    assert_eq!(state.step, ChatBusySwitchStep::Settling);
    assert_eq!(stringify(&state), text);
    assert_eq!(stringify(&ChatBusySwitchState { goal: Some(ChatBusySwitchGoal::Held), ..state }), text.replace("null", r#""held""#));
}
