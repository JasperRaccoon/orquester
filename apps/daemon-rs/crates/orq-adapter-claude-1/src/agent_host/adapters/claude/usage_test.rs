//! Port of apps/daemon/src/agent-host/adapters/claude/usage.test.ts
//!
//! Token usage and subscription windows (§4.1, §4.2, §4.5 "Token usage").
use super::*;
use serde_json::json;

const CHECKED_AT: &str = "2026-09-21T00:00:00.000Z";

fn turn(usage: Option<&Value>, result_subtype: &str, has_subagents: bool, terminal_status: RuntimeTurnState) -> TurnTokenUsage {
    let result_subtype = Some(result_subtype);
    normalize_turn_token_usage(NormalizeTurnTokenUsageInput { usage, result_subtype, has_subagents, terminal_status })
}
fn limits_of(response: &Value) -> ClaudeUsageLimits {
    usage_response_to_limits(UsageResponseToLimitsInput { response: Some(response), checked_at: CHECKED_AT }).unwrap()
}
fn ids(windows: &[ProviderUsageWindow]) -> Vec<&str> {
    windows.iter().map(|window| window.id.as_str()).collect()
}
fn no_names() -> ClaudeScopedLimitNames {
    ClaudeScopedLimitNames::default()
}
fn fable() -> ClaudeScopedLimitNames {
    ClaudeScopedLimitNames { overage_included: Some("Fable".to_owned()) }
}
/// The `result` of the first control frame of fixture 13 whose `op` starts with `op`.
fn control_result(op: &str) -> Value {
    let raw = rt::testing::fixture("claude/13-probe-never-yielding.ndjson");
    let frames = raw.split('\n').filter(|line| !str16::trim(line).is_empty()).map(|line| json::parse(line).unwrap());
    let is_op = |frame: &Value| {
        json::get_str(frame, &["kind"]) == Some("control")
            && json::get_str(frame, &["data", "op"]).is_some_and(|name| name.starts_with(op))
    };
    let frame = frames.into_iter().find(is_op).expect("fixture 13 carries the capture");
    json::get(&frame, &["data", "result"]).unwrap().clone()
}

/// "counts cache reads and writes as input"
#[test]
fn counts_cache_reads_and_writes_as_input() {
    let usage = json!({
        "input_tokens": 2, "cache_creation_input_tokens": 21_536, "cache_read_input_tokens": 10, "output_tokens": 4
    });
    let turn = turn(Some(&usage), "success", false, RuntimeTurnState::Completed);
    assert_eq!(turn.usage_status, TurnTokenUsageStatus::Complete);
    assert_eq!(turn.input_tokens, Some(21_548));
    assert_eq!(turn.output_tokens, Some(4));
    assert_eq!(turn.cached_input_tokens, Some(10));
    assert_eq!(turn.cache_creation_tokens, Some(21_536));
    assert!(!turn.has_subagents);
}

/// "is partial when the turn did not end successfully"
#[test]
fn is_partial_when_the_turn_did_not_end_successfully() {
    let usage = json!({ "input_tokens": 5, "output_tokens": 1 });
    let turn = turn(Some(&usage), "error_during_execution", true, RuntimeTurnState::Interrupted);
    assert_eq!(turn.usage_status, TurnTokenUsageStatus::Partial);
    assert!(turn.has_subagents);
}

/// "is unavailable when the turn produced none"
#[test]
fn is_unavailable_when_the_turn_produced_none() {
    for usage in [None, Some(Value::Null), Some(json!({})), Some(json!("nope"))] {
        let turn = turn(usage.as_ref(), "success", false, RuntimeTurnState::Completed);
        assert_eq!(turn.usage_status, TurnTokenUsageStatus::Unavailable, "{usage:?}");
    }
}

/// "reports reasoning tokens as a subset of output"
#[test]
fn reports_reasoning_tokens_as_a_subset_of_output() {
    let usage = json!({ "input_tokens": 1, "output_tokens": 100, "output_tokens_details": { "thinking_tokens": 40 } });
    assert_eq!(turn(Some(&usage), "success", false, RuntimeTurnState::Completed).reasoning_tokens, Some(40));
}

/// "prefers the last usage iteration for the live context reading"
#[test]
fn prefers_the_last_usage_iteration_for_the_live_context_reading() {
    let usage = json!({
        "input_tokens": 1, "output_tokens": 1,
        "iterations": [{ "input_tokens": 10, "output_tokens": 1 }, { "input_tokens": 500, "output_tokens": 30 }]
    });
    let snapshot = normalize_active_token_usage(Some(&usage), Some(200_000), None).unwrap();
    assert_eq!(snapshot.used_tokens, 530);
    assert_eq!(snapshot.max_tokens, Some(200_000));
    // The wire shape has no `lastUsedTokens`.
    assert_eq!(json::stringify(&to_thread_token_usage(&snapshot)), r#"{"usedTokens":530,"maxTokens":200000}"#);
}

/// "clamps the reading to the context window"
#[test]
fn clamps_the_reading_to_the_context_window() {
    let snapshot = normalize_active_token_usage(Some(&json!({ "input_tokens": 500_000 })), Some(200_000), None).unwrap();
    assert_eq!(snapshot.used_tokens, 200_000);
}

/// "reads the widest context window off the result's per-model map"
#[test]
fn reads_the_widest_context_window_off_the_per_model_map() {
    let usage = json!({ "claude-haiku-4-5": { "contextWindow": 200_000 }, "claude-opus-4-8[1m]": { "contextWindow": 1_000_000 } });
    assert_eq!(max_context_window_from_model_usage(Some(&usage)), Some(1_000_000));
    assert_eq!(max_context_window_from_model_usage(None), None);
}

/// "turns a compaction boundary into before/after"
#[test]
fn turns_a_compaction_boundary_into_before_and_after() {
    let metadata = json!({ "trigger": "manual", "pre_tokens": 34_995, "post_tokens": 873 });
    let input =
        CompactBoundarySnapshotInput { compact_metadata: Some(&metadata), context_window: Some(200_000), ..Default::default() };
    let snapshot = compact_boundary_snapshot(input).unwrap();
    assert_eq!(snapshot.last_used_tokens, Some(34_995));
    assert_eq!(snapshot.used_tokens, 873);
    assert_eq!(compact_boundary_snapshot(CompactBoundarySnapshotInput::default()), None);
}

/// "normalises a task usage rollup or nothing at all"
#[test]
fn normalises_a_task_usage_rollup_or_nothing_at_all() {
    let usage = json!({ "total_tokens": 11_447, "tool_uses": 1, "duration_ms": 1424 });
    let expected = RuntimeTaskUsage { total_tokens: 11_447, tool_uses: Some(1), duration_ms: Some(1424), ..Default::default() };
    assert_eq!(normalize_task_usage(Some(&usage)), Some(expected));
    assert_eq!(normalize_task_usage(Some(&json!({ "tool_uses": 2 }))), None);
    assert_eq!(normalize_task_usage(Some(&json!("nope"))), None);
}

/// "derives a total from input + output when none is stated"
#[test]
fn derives_a_total_from_input_and_output_when_none_is_stated() {
    assert_eq!(claude_total_processed_tokens(Some(&json!({ "input_tokens": 3, "output_tokens": 4 }))), Some(7));
    assert_eq!(claude_total_processed_tokens(Some(&json!({ "total_tokens": 99 }))), Some(99));
    assert_eq!(claude_total_processed_tokens(Some(&json!({}))), None);
}

/// "reads the captured response into §4.1's window shape"
#[test]
fn reads_the_captured_response_into_the_window_shape() {
    let ClaudeUsageLimits { limits, names } = limits_of(&control_result("usage_"));
    assert_eq!(limits.unavailable, None);
    let by_id = |id: &str| limits.windows.iter().find(|window| window.id == id).unwrap();

    assert_eq!(by_id("session").used_percent, 83.0);
    assert_eq!(by_id("session").kind, ProviderUsageWindowKind::Session);
    assert_eq!(by_id("weekly_all").used_percent, 66.0);

    // A `weekly_scoped` row is distinguished ONLY by its scope, so two of them must not collapse onto one id.
    let scoped = by_id("weekly_scoped:fable");
    assert_eq!(scoped.used_percent, 59.0);
    assert_eq!(scoped.label, "Weekly · Fable");
    assert_eq!(names, fable());

    // The dozen null codename windows are skipped, not rendered.
    assert_eq!(limits.windows.len(), 3);
    assert!(limits.windows.iter().all(|window| window.resets_at.is_some()));
}

/// "clears the bars for a login with no subscription windows"
#[test]
fn clears_the_bars_for_a_login_with_no_subscription_windows() {
    let limits = limits_of(&json!({ "rate_limits_available": false, "rate_limits": null })).limits;
    assert_eq!(limits.unavailable.unwrap().reason, ProviderUsageUnavailableReason::Unsupported);
    assert_eq!(limits.windows, []);
}

/// "falls back to the legacy map when limits[] is absent"
#[test]
fn falls_back_to_the_legacy_map_when_limits_is_absent() {
    let ClaudeUsageLimits { limits, names } = limits_of(&json!({
        "rate_limits_available": true,
        "rate_limits": {
            "five_hour": { "utilization": 12, "resets_at": "2026-09-21T05:40:00Z" },
            "seven_day": { "utilization": 34, "resets_at": null },
            "nimbus_quill": null,
            "model_scoped": [{ "display_name": "Fable", "utilization": 7, "resets_at": "2026-09-22T04:00:00Z" }]
        }
    }));
    assert_eq!(ids(&limits.windows), ["session", "weekly_all", "weekly_scoped:fable"]);
    assert_eq!(names, fable());
}

/// "reads both account windows off CLI 2.1.280's unifiedWindows"
#[test]
fn reads_both_account_windows_off_unified_windows() {
    // Verbatim shape of a live 2.1.280 frame (raw.ndjson, 2026-09-28).
    let info = json!({
        "status": "allowed",
        "resetsAt": 1790623200,
        "rateLimitType": "five_hour",
        "overageStatus": "rejected",
        "overageDisabledReason": "out_of_credits",
        "isUsingOverage": false,
        "unifiedWindows": {
            "five_hour": { "utilization": 0.04, "resetsAt": 1790623200 },
            "seven_day": { "utilization": 0.16, "resetsAt": 1791158400 },
            "some_future_window": { "utilization": 0.5, "resetsAt": 1791158400 }
        }
    });
    let expected = json!({
        "windows": [
            {
                "id": "session", "kind": "session", "label": "Session", "windowDurationMins": 300, "usedPercent": 4,
                "resetsAt": rt::date::iso(1790623200 * 1000)
            },
            {
                "id": "weekly_all", "kind": "weekly", "label": "Weekly", "windowDurationMins": 7 * 24 * 60, "usedPercent": 16,
                "resetsAt": rt::date::iso(1791158400 * 1000)
            }
        ]
    });
    let update = rate_limit_event_to_update(Some(&info), &no_names()).unwrap();
    assert!(json::deep_equal(&json::to_value(&update), &expected), "{update:?}");
    // A malformed block falls back to the top-level fields.
    let malformed = json!({ "rateLimitType": "five_hour", "status": "allowed", "unifiedWindows": { "five_hour": {} } });
    assert_eq!(rate_limit_event_to_update(Some(&malformed), &no_names()), None);
}

/// "maps a streamed event onto the row the probe drew, or onto nothing"
#[test]
fn maps_a_streamed_event_onto_the_row_the_probe_drew_or_nothing() {
    let update = |info: Value, names: &ClaudeScopedLimitNames| rate_limit_event_to_update(Some(&info), names);
    let streamed =
        update(json!({ "rateLimitType": "five_hour", "utilization": 0.98, "resetsAt": 1789969200 }), &no_names()).unwrap();
    assert_eq!(streamed.windows[0].id, "session");
    assert_eq!(streamed.windows[0].used_percent, 98.0);
    assert!(streamed.windows[0].resets_at.is_some());

    // No percentage on the wire means no row can be drawn.
    assert_eq!(update(json!({ "rateLimitType": "five_hour", "status": "allowed" }), &no_names()), None);
    // A scoped bucket no probe has named is never guessed at.
    let scoped = json!({ "rateLimitType": "seven_day_overage_included", "utilization": 0.5 });
    assert_eq!(update(scoped.clone(), &no_names()), None);
    assert_eq!(ids(&update(scoped, &fable()).unwrap().windows), ["weekly_scoped:fable"]);
}

/// "recognises a blocking window and its recovery"
#[test]
fn recognises_a_blocking_window_and_its_recovery() {
    assert!(is_rate_limit_blocking(Some(&json!({ "status": "rejected", "overageStatus": "rejected" }))));
    assert!(!is_rate_limit_blocking(Some(&json!({ "status": "rejected", "isUsingOverage": true }))));
    assert!(!is_rate_limit_blocking(Some(&json!({ "status": "allowed" }))));
    assert!(is_rate_limit_clearing(Some(&json!({ "status": "allowed_warning" }))));
    assert!(!is_rate_limit_clearing(Some(&json!({ "status": "rejected" }))));
}

/// The `/context` accounting, without `dropped`.
fn context_usage(dropped: &str) -> Value {
    let mut response = json!({
        "categories": [
            { "name": "System prompt", "tokens": 106, "kind": "used" },
            { "name": "Messages", "tokens": 8, "kind": "used" },
            { "name": "Autocompact buffer", "tokens": 33_000, "kind": "buffer" },
            { "name": "System tools (deferred)", "tokens": 13_467, "kind": "deferred" },
            { "name": "Free space", "tokens": 984_132, "kind": "free" }
        ],
        "totalTokens": 15_868,
        "maxTokens": 1_000_000,
        "rawMaxTokens": 1_000_000,
        "percentage": 2,
        "autoCompactThreshold": 967_000,
        "isAutoCompactEnabled": true,
        "model": "claude-opus-4-8[1m]",
        "apiUsage": null
    });
    json::delete(response.as_object_mut().unwrap(), dropped);
    response
}

/// "derives the threshold from the buffer rows when the CLI reports none"
#[test]
fn derives_the_threshold_from_the_buffer_rows_when_the_cli_reports_none() {
    let snapshot = context_usage_snapshot(Some(&context_usage("autoCompactThreshold")), None).unwrap();
    assert_eq!(snapshot.auto_compact_at_tokens, Some(1_000_000 - 33_000));
}

/// "carries no threshold and says so when auto-compaction is off"
#[test]
fn carries_no_threshold_and_says_so_when_auto_compaction_is_off() {
    let mut response = context_usage("");
    response["isAutoCompactEnabled"] = json!(false);
    let snapshot = context_usage_snapshot(Some(&response), None).unwrap();
    assert_eq!(snapshot.auto_compact_at_tokens, None);
    assert_eq!(snapshot.compacts_automatically, Some(false));
}

/// "falls back to maxTokens when rawMaxTokens is missing, and keeps the known total"
#[test]
fn falls_back_to_max_tokens_and_keeps_the_known_total() {
    let snapshot = context_usage_snapshot(Some(&context_usage("rawMaxTokens")), Some(4_000_000)).unwrap();
    assert_eq!(snapshot.max_tokens, Some(1_000_000));
    assert_eq!(snapshot.total_processed_tokens, Some(4_000_000));
}

/// "refuses a malformed or empty response rather than emitting a zeroed meter"
#[test]
fn refuses_a_malformed_or_empty_response() {
    let zero = json!({ "totalTokens": 0, "rawMaxTokens": 200_000, "isAutoCompactEnabled": true });
    for response in [Value::Null, json!({ "totalTokens": "lots" }), zero] {
        assert_eq!(context_usage_snapshot(Some(&response), None), None, "{response}");
    }
}

/// "reads the real captured payload of fixture 13"
#[test]
fn reads_the_real_captured_payload_of_fixture_13() {
    let snapshot = context_usage_snapshot(Some(&control_result("getContextUsage")), None).unwrap();
    assert_eq!(snapshot.used_tokens, 15_868);
    assert_eq!(snapshot.max_tokens, Some(1_000_000));
    assert_eq!(snapshot.auto_compact_at_tokens, Some(967_000));
}

/// "sums every model's input, output and cache counts"
#[test]
fn sums_every_models_input_output_and_cache_counts() {
    let total = total_processed_from_model_usage(Some(&json!({
        "claude-opus-4-8[1m]": {
            "inputTokens": 100, "outputTokens": 20, "cacheReadInputTokens": 1_000, "cacheCreationInputTokens": 500,
            "contextWindow": 1_000_000
        },
        "claude-haiku-4-5": {
            "inputTokens": 7, "outputTokens": 3, "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0, "contextWindow": 200_000
        }
    })));
    assert_eq!(total, Some(1_630));
}

/// "is undefined for a missing or empty map, so the caller can fall back"
#[test]
fn is_none_for_a_missing_or_empty_map() {
    assert_eq!(total_processed_from_model_usage(None), None);
    assert_eq!(total_processed_from_model_usage(Some(&json!({}))), None);
    assert_eq!(total_processed_from_model_usage(Some(&json!("nope"))), None);
}

/// Not in the TS suite: the sentence, read off `describeUsageLimit` under Node 24.
#[test]
fn a_usage_limit_is_described_with_its_wait() {
    let describe = |info: Value, names: &ClaudeScopedLimitNames| {
        describe_usage_limit(DescribeUsageLimitInput { info: Some(&info), now_ms: 1_000_000, names })
    };
    let sentence = |rest: &str| format!("Claude usage limit reached. This turn is paused until the {rest}.");
    let table = [
        (json!({ "rateLimitType": "five_hour", "resetsAt": 1060 }), no_names(), "5-hour limit resets in 1m"),
        (json!({ "rateLimitType": "seven_day", "resetsAt": 8200 }), no_names(), "7-day limit resets in 2h"),
        (json!({ "rateLimitType": "seven_day_overage_included", "resetsAt": 4661 }), fable(), "7-day Fable limit resets in 1h 2m"),
        (json!({ "rateLimitType": "seven_day_overage_included", "resetsAt": 999 }), no_names(), "7-day model limit resets"),
        (json!({ "rateLimitType": "unheard_of", "resetsAt": 9_999_999 }), no_names(), "limit resets"),
        (Value::Null, no_names(), "limit resets"),
    ];
    for (info, names, expected) in table {
        assert_eq!(describe(info, &names), sentence(expected));
    }
}

/// Not in the TS suite: odd rows of `limits[]` and of the legacy map, read off `usageResponseToLimits` under Node 24.
#[test]
fn odd_usage_rows_are_skipped_clamped_or_refused_as_in_ts() {
    let response = |rate_limits: Value| json!({ "rate_limits_available": true, "rate_limits": rate_limits });
    let rows = |response: &Value| -> Vec<(String, String, f64, Option<String>)> {
        let windows = limits_of(response).limits.windows;
        windows.into_iter().map(|window| (window.id, window.label, window.used_percent, window.resets_at)).collect()
    };
    let row = |id: &str, label: &str, used: f64, resets_at: Option<&str>| {
        (id.to_owned(), label.to_owned(), used, resets_at.map(str::to_owned))
    };
    let limits = response(json!({ "limits": [
        5,
        { "kind": "session", "percent": -4, "resets_at": "nope" },
        { "kind": "weekly_all", "percent": 12.349, "resets_at": "2026-09-21T05:40:00Z" },
        { "kind": "weekly_scoped", "percent": 200, "scope": { "model": null } },
        { "kind": "weekly_scoped", "percent": 200, "scope": { "model": { "display_name": " Opus 5 (x) " } } },
        { "kind": "weekly_scoped", "percent": 1, "scope": { "model": { "display_name": "Z" } } },
        { "kind": "odd", "percent": 1 }
    ] }));
    let expected = [
        row("session", "Session", 0.0, None),
        row("weekly_all", "Weekly", 12.3, Some("2026-09-21T05:40:00.000Z")),
        row("weekly_scoped:opus_5_x_", "Weekly · Opus 5 (x)", 100.0, None),
        row("weekly_scoped:z", "Weekly · Z", 1.0, None),
    ];
    assert_eq!(rows(&limits), expected);
    assert_eq!(limits_of(&limits).names.overage_included.as_deref(), Some("Opus 5 (x)"));

    let legacy = response(json!({
        "limits": [],
        "five_hour": { "utilization": "1" },
        "model_scoped": [null, { "display_name": " ", "utilization": 3.05 }, { "display_name": "B" }]
    }));
    assert_eq!(rows(&legacy), [row("weekly_scoped:", "Weekly · ", 3.1, None)]);
    assert_eq!(limits_of(&legacy).names.overage_included.as_deref(), Some(""));

    let array = limits_of(&response(json!([]))).limits;
    assert!(array.windows.is_empty() && array.unavailable.is_none());
    let null_row = response(json!({ "limits": [null] }));
    let refused = usage_response_to_limits(UsageResponseToLimitsInput { response: Some(&null_row), checked_at: CHECKED_AT });
    assert_eq!(refused.unwrap_err().message(), "Cannot read properties of null (reading 'kind')");
}

/// Not in the TS suite: `rateLimitResetsAtIso` and `claudePromptCacheTtlMs` under Node 24.
#[test]
fn a_reset_time_and_a_cache_lifetime_are_read_or_none() {
    for (resets_at, expected) in [
        (json!(1790623200), Some("2026-09-28T19:20:00.000Z")),
        (json!(1790623200.1239), Some("2026-09-28T19:20:00.123Z")),
        (json!(0), None),
        (json!(1e18), None),
        (json!("1"), None),
    ] {
        let info = json!({ "resetsAt": resets_at });
        assert_eq!(rate_limit_resets_at_iso(Some(&info)).as_deref(), expected, "{info}");
    }
    let five_minutes = json!({ "ephemeral_5m_input_tokens": 2 });
    for (usage, expected) in [
        (json!({ "cache_creation": { "ephemeral_1h_input_tokens": 1, "ephemeral_5m_input_tokens": 2 } }), Some(3_600_000)),
        (json!({ "cache_creation": null, "iterations": [{ "cache_creation": five_minutes }, 3] }), Some(300_000)),
        (json!({ "cache_creation": [], "iterations": [{ "cache_creation": five_minutes }] }), None),
        (json!({ "cache_creation": { "ephemeral_5m_input_tokens": 0.4 } }), None),
    ] {
        assert_eq!(claude_prompt_cache_ttl_ms(Some(&usage)), expected, "{usage}");
    }
}

/// Not in the TS suite: rounding, clamping and unreadable counts, read off `usage.ts` under Node 24.
#[test]
fn odd_token_counts_are_rounded_clamped_or_left_out() {
    let boundary = |post_tokens: Value| {
        let metadata = json!({ "post_tokens": post_tokens });
        let compact_metadata = Some(&metadata);
        let input =
            CompactBoundarySnapshotInput { compact_metadata, context_window: Some(500), total_processed_tokens: Some(600) };
        compact_boundary_snapshot(input)
    };
    let snapshot = boundary(json!(873.5)).unwrap();
    assert_eq!((snapshot.used_tokens, snapshot.max_tokens, snapshot.total_processed_tokens), (500, Some(500), Some(600)));
    assert_eq!(snapshot.last_used_tokens, None);
    assert_eq!(boundary(json!(0.4)), None);

    let counts = |usage: Value, subtype: &str, status: RuntimeTurnState| {
        let turn = turn(Some(&usage), subtype, false, status);
        (turn.usage_status, turn.input_tokens, turn.output_tokens, turn.reasoning_tokens)
    };
    use TurnTokenUsageStatus::{Partial, Unavailable};
    let unreadable = json!({ "input_tokens": 1, "output_tokens": 2, "cache_read_input_tokens": "x" });
    assert_eq!(counts(unreadable, "success", RuntimeTurnState::Completed), (Partial, None, Some(2), None));
    let zero = json!({ "input_tokens": 0 });
    assert_eq!(counts(zero.clone(), "error", RuntimeTurnState::Completed), (Unavailable, None, None, None));
    assert_eq!(counts(zero, "success", RuntimeTurnState::Completed), (Partial, Some(0), None, None));
    let interrupted = json!({
        "input_tokens": 3, "output_tokens": 2, "cache_read_input_tokens": null, "output_tokens_details": { "thinking_tokens": 9 }
    });
    assert_eq!(counts(interrupted, "success", RuntimeTurnState::Interrupted), (Partial, Some(3), Some(2), Some(2)));

    // A buffer as large as the window gives no threshold.
    let full = json!({
        "totalTokens": 10, "rawMaxTokens": -1, "maxTokens": 100, "isAutoCompactEnabled": true,
        "categories": [null, { "kind": "buffer", "tokens": 100 }]
    });
    let snapshot = context_usage_snapshot(Some(&full), Some(5)).unwrap();
    assert_eq!((snapshot.max_tokens, snapshot.auto_compact_at_tokens, snapshot.total_processed_tokens), (Some(100), None, None));
}
