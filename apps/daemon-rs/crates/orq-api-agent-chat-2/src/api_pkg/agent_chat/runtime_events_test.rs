//! No TS test file covers this module alone; these pin what the Rust shape adds: the flat JSON of an event and its nulls.
use super::*;
use serde_json::json;

fn round_trip(value: Value) -> RuntimeEvent {
    let event: RuntimeEvent = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(rt::json::stringify(&event), rt::json::stringify(&value));
    event
}

/// An event is one flat object, envelope first, and loses nothing on the way through the struct.
#[test]
fn an_event_round_trips_as_one_flat_object() {
    let event = round_trip(json!({
        "eventId": "e1", "threadId": "t1", "createdAt": "2026-01-01T00:00:00.000Z", "turnId": "u1",
        "raw": { "source": "acp.grok.extension", "payload": null },
        "type": "task.completed",
        "payload": {
            "taskType": "subagent", "agentIndex": 0, "phases": [{ "index": 1, "title": "a" }],
            "taskId": "k1", "status": "stopped", "usage": { "totalTokens": 12, "durationMs": 5 }, "exitCode": -1
        }
    }));
    let task = event.as_task_completed().unwrap();
    assert_eq!((task.turn_id.as_deref(), task.payload.agent_index), (Some("u1"), Some(0)));
    assert!(event.as_task_updated().is_none() && !is_historical_runtime_event(&event));
}

/// `detail: null`, `stopReason: null` and unknown usage keys are data, not absence.
#[test]
fn explicit_nulls_and_unknown_usage_keys_survive() {
    let event = round_trip(json!({
        "eventId": "e1", "threadId": "t1", "createdAt": "now", "raw": { "source": "history.replay", "payload": {} },
        "type": "turn.completed",
        "payload": {
            "state": "completed", "stopReason": null,
            "tokenUsage": { "usageScope": "main_agent", "hasSubagents": false, "usageStatus": "partial", "inputTokens": 3, "later": 1 }
        }
    }));
    assert!(is_historical_runtime_event(&event));
    let warning = round_trip(json!({
        "eventId": "e2", "threadId": "t1", "createdAt": "now", "type": "runtime.warning", "payload": { "message": "m", "detail": null }
    }));
    assert_eq!(warning.as_runtime_warning().unwrap().payload.detail, Some(Value::Null));
}

/// The nesting rule of `classifyTaskAgentKind`, whose TS test lives with `contracts.test.ts`.
#[test]
fn a_nested_task_without_a_type_is_background() {
    let kind = |task_type, agent_id| classify_task_agent_kind(ClassifyTaskAgentKindInput { task_type, agent_id });
    assert_eq!(kind(None, None), TaskAgentKind::Agent);
    assert_eq!(kind(None, Some("a1")), TaskAgentKind::Background);
    assert_eq!(kind(None, Some(" ")), TaskAgentKind::Agent);
    assert_eq!(kind(Some("subagent"), Some("a1")), TaskAgentKind::Agent);
    assert_eq!(kind(Some("goal"), None), TaskAgentKind::Background);
}

/// TS only casts a persisted turn's usage: an odd or missing field costs that field, never the counts beside it, and is written back as it came.
#[test]
fn a_usage_with_odd_fields_keeps_its_counts() {
    let read = |value: Value| serde_json::from_value::<TurnTokenUsage>(value).unwrap();
    let odd = json!({ "usageStatus": "estimated", "usageScope": "main_agent", "hasSubagents": true, "inputTokens": 3, "outputTokens": 1.5, "reasoningTokens": null });
    let usage = read(odd.clone());
    assert_eq!((usage.input_tokens, usage.output_tokens, usage.has_subagents), (Some(3), None, true));
    assert_eq!(usage.usage_status, TurnTokenUsageStatus::Partial);
    assert_eq!(serde_json::to_value(&usage).unwrap(), odd);
    assert_eq!(rt::json::stringify(&usage).matches("usageStatus").count(), 1);
    let bare = read(json!({ "outputTokens": 7.0 }));
    assert_eq!((bare.output_tokens, bare.has_subagents), (Some(7), false));
}

/// What a host of another version answers or an older snapshot holds, cast in TS: no field refuses the record around it.
#[test]
fn cast_records_tolerate_missing_and_odd_fields() {
    let raw = json!({
        "windows": [{ "id": "w", "kind": "daily", "usedPercent": 12.5, "windowDurationMins": "300" }, 7], "unavailable": { "reason": "later" }
    });
    let limits: ProviderUsageLimits = serde_json::from_value(raw.clone()).unwrap();
    assert_eq!(rt::json::stringify(&limits), raw.to_string(), "and is passed on as it came");
    let window = &limits.windows[0];
    assert_eq!((limits.windows.len(), window.kind, window.used_percent, window.window_duration_mins), (1, ProviderUsageWindowKind::Other, 12.5, None));
    assert_eq!(limits.unavailable.unwrap().reason, ProviderUsageUnavailableReason::ProbeFailed);

    let raw = json!({
        "id": "q", "question": "?", "isSecret": true, "multiSelect": "yes", "options": [{ "label": "a", "preview": { "text": "x" }, "previewFormat": "svg" }]
    });
    let question: UserInputQuestion = serde_json::from_value(raw.clone()).unwrap();
    assert_eq!(rt::json::stringify(&question), raw.to_string());
    assert_eq!((question.header.as_str(), question.multi_select, question.is_secret), ("", None, Some(true)));
    assert_eq!((question.options[0].label.as_str(), &question.options[0].preview, question.options[0].preview_format), ("a", &None, None));

    let option: ApprovalOption = serde_json::from_value(json!({ "decision": "acceptOnce", "warning": 1 })).unwrap();
    assert_eq!((option.decision, option.label.as_str(), option.warning), (ApprovalDecision::Unknown("acceptOnce"), "", None));
    let phase: TaskWorkflowPhase = serde_json::from_value(json!({ "index": 2.0 })).unwrap();
    assert_eq!((phase.index, phase.title.as_str()), (2, ""));
    let handles: TaskRunHandles = serde_json::from_value(json!({ "runId": 7, "sessionUrl": "https://x" })).unwrap();
    assert_eq!((handles.run_id, handles.session_url.as_deref()), (None, Some("https://x")));
}
