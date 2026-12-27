//! Port of packages/api/src/agent-chat/failure-reason.test.ts
use super::*;
use serde_json::json;

fn activity(activity_kind: &str, payload: Value) -> ThreadActivityItem {
    let is_error = activity_kind == "runtime.error";
    let tone = if is_error { ThreadActivityTone::Error } else { ThreadActivityTone::Info };
    ThreadActivityItem {
        summary: if is_error { "Runtime error" } else { "summary" }.into(),
        turn_id: Some("turn-1".into()),
        ..ThreadActivityItem::new("a1", tone, activity_kind, payload, "2026-09-28T10:00:01.000Z")
    }
}

fn failure_of(activity_kind: &str, payload: Value) -> Option<ActivityFailureReason> {
    failure_reason_of_activity(&activity(activity_kind, payload))
}

/// the structured reason and reset are read off the payload
#[test]
fn the_structured_reason_and_reset_are_read_off_the_payload() {
    assert_eq!(
        failure_of(
            "runtime.error",
            json!({ "message": "Rate limit", "class": "provider_error", "reason": "usage_limit", "resetsAt": "2026-09-28T22:40:00Z" })
        ),
        Some(ActivityFailureReason {
            reason: AccountFailureReason::UsageLimit,
            resets_at: Some("2026-09-28T22:40:00.000Z".into()),
            message: "Rate limit".into(),
            tone: ThreadActivityTone::Error,
            legacy: false,
        })
    );
    assert_eq!(
        failure_of("runtime.warning", json!({ "message": "x", "reason": "auth" })),
        Some(ActivityFailureReason {
            reason: AccountFailureReason::Auth,
            resets_at: None,
            message: "x".into(),
            tone: ThreadActivityTone::Info,
            legacy: false,
        })
    );
}

/// an unreadable reset is dropped, never guessed
#[test]
fn an_unreadable_reset_is_dropped() {
    let failure = failure_of(
        "runtime.error",
        json!({ "message": "m", "class": "provider_error", "reason": "usage_limit", "resetsAt": "soon" }),
    )
    .unwrap();
    assert_eq!(failure.reason, AccountFailureReason::UsageLimit);
    assert_eq!(failure.resets_at, None);
}

/// only runtime.error and runtime.warning rows name a failure
#[test]
fn only_runtime_error_and_warning_rows_name_a_failure() {
    assert_eq!(failure_of("tool.completed", json!({ "message": "m", "reason": "usage_limit" })), None);
    assert_eq!(failure_of("runtime.error", json!({ "message": "boom", "class": "provider_error" })), None);
}

/// an unknown reason is no failure this reader knows — and never read by its text
#[test]
fn an_unknown_reason_is_no_failure_this_reader_knows() {
    assert_eq!(failure_of("runtime.error", json!({ "message": "Claude usage limit reached. x", "reason": "quota_v2" })), None);
}

/// an overload is the provider's failure: never an account failure, read by its own reader
#[test]
fn an_overload_is_the_providers_failure() {
    let row = activity("runtime.error", json!({ "message": "Selected model is at capacity.", "reason": "overloaded" }));
    assert_eq!(failure_reason_of_activity(&row), None, "no workflow fails over on it");
    assert_eq!(overload_of_activity(&row).as_deref(), Some("Selected model is at capacity."));
    assert_eq!(overload_of_activity(&activity("runtime.warning", json!({ "message": "retrying", "reason": "overloaded" }))), None);
    assert_eq!(overload_of_activity(&activity("runtime.error", json!({ "message": "x", "reason": "usage_limit" }))), None);
}

/// legacy: the adapters' real sentences
#[test]
fn legacy_the_adapters_real_sentences() {
    for message in [
        "Claude usage limit reached. This turn is paused until the 5-hour limit resets in 2h 5m.",
        "Claude usage limit reached. Send the message again once the limit resets.",
        "Grok usage limit reached. Try again later.",
    ] {
        let failure = failure_of("runtime.warning", json!({ "message": message })).unwrap();
        assert_eq!(failure.reason, AccountFailureReason::UsageLimit);
    }
    let failure = failure_of(
        "runtime.error",
        json!({
            "message": "Claude is not logged in for this account. Open Settings → Accounts and sign in again.",
            "class": "permission_error"
        }),
    )
    .unwrap();
    assert_eq!(failure.reason, AccountFailureReason::Auth);
}

/// legacy: a parked-turn warning's reset comes from its rate_limit_info detail
#[test]
fn legacy_a_parked_turn_warnings_reset_comes_from_its_detail() {
    let failure = failure_of(
        "runtime.warning",
        json!({
            "message": "Claude usage limit reached. This turn is paused until the 5-hour limit resets in 2h.",
            "detail": { "status": "rejected", "resetsAt": 1_789_969_200, "rateLimitType": "five_hour" }
        }),
    )
    .unwrap();
    assert_eq!(failure.resets_at.as_deref(), Some("2026-09-21T05:40:00.000Z"));
    assert!(failure.legacy);
}

/// legacy: a prefix only counts at the start, and not when a reason is present
#[test]
fn legacy_a_prefix_only_counts_at_the_start_and_without_a_reason() {
    assert_eq!(failure_of("runtime.error", json!({ "message": "Note: Claude usage limit reached." })), None);
    let structured = failure_of("runtime.error", json!({ "message": "Claude usage limit reached.", "reason": "auth" })).unwrap();
    assert_eq!(structured.reason, AccountFailureReason::Auth);
    assert!(!structured.legacy);
}

/// the summary stands in for a payload with no message
#[test]
fn the_summary_stands_in_for_a_payload_with_no_message() {
    let row = ThreadActivityItem {
        summary: "Grok usage limit reached.".into(),
        ..activity("runtime.warning", json!({ "reason": "usage_limit" }))
    };
    assert_eq!(failure_reason_of_activity(&row).unwrap().message, "Grok usage limit reached.");
}
