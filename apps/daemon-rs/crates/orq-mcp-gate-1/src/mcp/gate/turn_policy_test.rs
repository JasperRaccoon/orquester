//! Port of apps/daemon/src/mcp/gate/turn-policy.test.ts
use super::{
    TurnPolicyCaller, assert_exchange_room, assert_target_mode_not_broader, caused_by_for, exchange_of_turn, opened_thread_runtime_mode,
    runtime_modes_up_to,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeMode, Turn};
use serde_json::json;
use std::fmt::Debug;

const MODES: [RuntimeMode; 4] = [RuntimeMode::ApprovalRequired, RuntimeMode::AutoAcceptEdits, RuntimeMode::Auto, RuntimeMode::FullAccess];

fn caller(runtime_mode: &str) -> TurnPolicyCaller {
    TurnPolicyCaller { thread_id: "me".into(), title: "Main".into(), runtime_mode: runtime_mode.into(), planning: false }
}

#[track_caller]
fn assert_denied<T: Debug>(result: rt::Result<T>, what: &str) {
    assert_eq!(result.expect_err(what).code(), Some("PERMISSION_DENIED"), "{what}");
}

/// "(a) a target broader than the caller is refused; the same or narrower is not"
#[test]
fn a_target_broader_than_the_caller_is_refused() {
    for (i, caller_mode) in MODES.into_iter().enumerate() {
        for (j, target_mode) in MODES.into_iter().enumerate() {
            let what = format!("{caller_mode} → {target_mode}");
            let check = assert_target_mode_not_broader(&caller(caller_mode.as_str()), "t", target_mode.as_str());
            if j > i { assert_denied(check, &what) } else { check.expect(&what) }
        }
    }
}

/// "(a) a thread the caller opens runs in its mode by default, or a narrower one named; a broader one is refused"
#[test]
fn a_thread_the_caller_opens_runs_in_its_mode_or_a_narrower_one() {
    for (i, caller_mode) in MODES.into_iter().enumerate() {
        let c = caller(caller_mode.as_str());
        assert_eq!(opened_thread_runtime_mode(&c, None).unwrap(), caller_mode);
        assert_eq!(runtime_modes_up_to(caller_mode.as_str()), MODES[..=i]);
        for (j, requested) in MODES.into_iter().enumerate() {
            let what = format!("{caller_mode} → {requested}");
            let pick = opened_thread_runtime_mode(&c, Some(requested));
            if j > i { assert_denied(pick, &what) } else { assert_eq!(pick.expect(&what), requested, "{what}") }
        }
    }
}

/// "(a) an unknown mode fails closed: a caller's is the narrowest (reaches nothing, opens nothing broader), a target's the broadest"
#[test]
fn an_unknown_mode_fails_closed() {
    let unknown = "god-mode";
    let odd = caller(unknown);
    assert_eq!(runtime_modes_up_to(unknown), []);
    for mode in MODES {
        assert_denied(assert_target_mode_not_broader(&odd, "t", mode.as_str()), mode.as_str());
        assert_denied(opened_thread_runtime_mode(&odd, Some(mode)), mode.as_str());
    }
    let opened = opened_thread_runtime_mode(&odd, None).unwrap();
    assert_eq!(opened, RuntimeMode::ApprovalRequired, "a chat opened by such a caller gets the narrowest mode");
    assert_denied(assert_target_mode_not_broader(&caller("full-access"), "t", unknown), "unknown target");
}

/// Not in the TS suite: the head's `causedBy` is the host's answer, read leniently, so an odd one must count as no exchange rather than
/// as one at hop 0 or with an empty id.
#[test]
fn only_a_readable_exchange_carries_on() {
    let turn = |caused_by| serde_json::from_value::<Turn>(json!({ "turnId": "t", "state": "running", "causedBy": caused_by })).unwrap();
    let exchange = exchange_of_turn(Some(&turn(json!({ "threadId": "a", "exchangeId": "ex", "hop": 7 }))));
    let last = caused_by_for("me", exchange.as_ref(), "new");
    assert_eq!((last.thread_id.as_str(), last.exchange_id.as_str(), last.hop), ("me", "ex", 8));
    assert_exchange_room(&last).unwrap();
    for odd in [
        json!(null),
        json!("ex"),
        json!({ "threadId": "a", "exchangeId": "ex", "hop": 1.5 }),
        json!({ "threadId": "a", "exchangeId": "ex" }),
        json!({ "threadId": 1, "exchangeId": "ex", "hop": 1 }),
        json!({ "threadId": "a", "exchangeId": "x".repeat(201), "hop": 1 }),
    ] {
        assert_eq!(exchange_of_turn(Some(&turn(odd.clone()))), None, "{odd}");
    }
    let first = caused_by_for("me", None, "new");
    assert_eq!((first.exchange_id.as_str(), first.hop), ("new", 1), "a user-authored turn starts one");
}
