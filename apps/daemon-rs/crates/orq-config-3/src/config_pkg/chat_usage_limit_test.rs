//! Port of packages/config/src/chat-usage-limit.test.ts
use super::test_support::with;
use super::*;
use rt::json::Value;
use serde_json::json;

/// The chat block of a tab record read with `fields` over its own.
#[track_caller]
fn chat(fields: Value) -> SessionChatRecord {
    let parsed = parse_sessions_config(&json!({
        "sessions": [{
            "id": "s1",
            "title": "chat",
            "order": 0,
            "projectPath": "/w/p",
            "refId": "claude",
            "kind": "agent-chat",
            "cwd": "/w/p",
            "createdAt": "2026-10-20T12:00:00.000Z",
            "chat": with(json!({ "threadId": "s1", "accountId": "acc1", "home": "account", "lastSeq": 3 }), fields)
        }]
    }))
    .unwrap();
    assert_eq!(parsed.sessions.len(), 1, "the tab survives");
    parsed.sessions[0].chat.clone().unwrap()
}
fn limit() -> Value {
    json!({
        "noticeId": "a1",
        "turnId": "t1",
        "detectedAt": "2026-10-20T12:00:00.000Z",
        "limitedAt": "2026-10-20T11:59:00.000Z",
        "resetAt": "2026-10-20T15:40:00.000Z",
        "accountId": "acc1",
        "parked": false,
        "autoResume": "armed",
        "resumeAt": "2026-10-20T15:40:45.000Z"
    })
}

/// the usage-limit settings default to resume on, failover off — also for an app.json without them
#[test]
fn the_usage_limit_settings_default_to_resume_on_failover_off() {
    let fresh: AgentPrefs = AGENT_PREFS_SCHEMA.parse_as(&json!({})).unwrap();
    assert_eq!([fresh.auto_resume_limited_chats, fresh.switch_account_on_usage_limit], [true, false]);
    let agents = parse_app_config(&json!({ "agents": { "continueThreadsAfterRestart": true } })).unwrap().agents;
    assert!(agents.auto_resume_limited_chats);
    assert!(!agents.switch_account_on_usage_limit);
    let set = json!({ "agents": { "autoResumeLimitedChats": false, "switchAccountOnUsageLimit": true } });
    assert!(parse_app_config(&set).unwrap().agents.switch_account_on_usage_limit);
}

/// a chat record's usage-limit state round-trips, keeping fields a newer daemon wrote
#[test]
fn a_usage_limit_state_round_trips() {
    let chat = chat(json!({
        "usageLimit": with(limit(), json!({ "futureField": { "x": 1 } })),
        "limitFailover": { "fromAccountId": "acc1", "toAccountId": "acc2", "at": "2026-10-20T12:01:00.000Z", "automatic": true, "note": "kept" }
    }));
    let usage_limit = chat.usage_limit.unwrap();
    assert_eq!(usage_limit.auto_resume, ChatUsageLimitAutoResume::Armed);
    assert_eq!(usage_limit.reset_at.as_deref(), limit()["resetAt"].as_str());
    assert_eq!(usage_limit.extra["futureField"], json!({ "x": 1 }));
    assert_eq!(chat.limit_failover.unwrap().extra["note"], "kept");
}

/// a malformed field falls back on its own; a block that does not parse is dropped, never the record
#[test]
fn a_malformed_field_falls_back_on_its_own() {
    let odd = json!({ "autoResume": "someday", "resetAt": "soon", "parked": "yes", "action": { "kind": "teleport" } });
    let tolerant = chat(json!({ "usageLimit": with(limit(), odd) })).usage_limit.unwrap();
    assert_eq!(tolerant.auto_resume, ChatUsageLimitAutoResume::Off);
    assert_eq!(tolerant.reset_at, None);
    assert!(!tolerant.parked);
    assert_eq!(tolerant.action, None);

    let broken = chat(json!({ "usageLimit": { "noticeId": 7 }, "limitFailover": "nope" }));
    assert_eq!(broken.usage_limit, None);
    assert_eq!(broken.limit_failover, None);
    assert_eq!(broken.last_seq, 3);
}

fn busy_switch() -> Value {
    json!({
        "commandId": "switch-1",
        "fromAccountId": "acc1",
        "toAccountId": "acc2",
        "startedAt": "2026-11-14T06:00:00.000Z",
        "step": "settling",
        "goal": "continuing"
    })
}

/// a chat record's busy account switch round-trips, keeping fields a newer daemon wrote
#[test]
fn a_busy_account_switch_round_trips() {
    let state = chat(json!({ "accountSwitch": with(busy_switch(), json!({ "futureField": [1] })) })).account_switch.unwrap();
    assert_eq!(state.step, ChatBusySwitchStep::Settling);
    assert_eq!(state.goal, Some(ChatBusySwitchGoal::Continuing));
    assert_eq!(state.extra["futureField"], json!([1]));
}

/// a busy switch with an unknown goal keeps going without one; one without its step or start is dropped alone
#[test]
fn a_busy_switch_with_an_unknown_goal_keeps_going_without_one() {
    assert_eq!(chat(json!({ "accountSwitch": with(busy_switch(), json!({ "goal": "orbiting" })) })).account_switch.unwrap().goal, None);
    for broken in [with(busy_switch(), json!({ "step": "teleporting" })), with(busy_switch(), json!({ "startedAt": "soon" })), json!("nope")] {
        assert_eq!(chat(json!({ "accountSwitch": broken })).account_switch, None, "{broken}");
    }
}
