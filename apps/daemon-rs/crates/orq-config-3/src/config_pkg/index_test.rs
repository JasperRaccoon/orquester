//! Port of packages/config/src/index.test.ts
use super::fs::{FsSandboxError, assert_inside_fs_root};
use super::test_support::{plain, same, with};
use super::*;
use rt::date::Date;
use rt::fs::MkdirOptions;
use rt::json::Value;
use serde_json::json;

fn session(record: Value) -> SessionsConfig {
    parse_sessions_config(&json!({ "version": 1, "sessions": [record] })).unwrap()
}

/// isValidName rejects traversal and empties
#[test]
fn is_valid_name_rejects_traversal_and_empties() {
    assert!(is_valid_name("project"));
    assert!(!is_valid_name(".hidden"));
    assert!(!is_valid_name("a/b"));
    assert!(!is_valid_name("a\\b"));
    // `""` is also what a caller passes for `undefined`.
    assert!(!is_valid_name(""));
}

/// a daemon.json written with the retired http.tailscaleServe flag still loads, the flag ignored
#[test]
fn a_daemon_json_with_the_retired_tailscale_serve_flag_still_loads() {
    let config = parse_daemon_config(&json!({
        "version": 1,
        "workspacesDir": "$userhome/workspaces",
        "logsDir": "$appdir/daemon/logs",
        "transports": { "http": { "enabled": true, "host": "127.0.0.1", "port": 7420, "passwordHash": "hash", "tailscaleServe": true } }
    }))
    .unwrap();
    assert!(config.transports.http.enabled);
    assert_eq!(config.transports.http.port, 7420);
    assert!(plain(&config)["transports"]["http"].get("tailscaleServe").is_none());
}

/// sessionRecordSchema round-trips accountId so reattach keeps the account pin
#[test]
fn session_record_round_trips_account_id() {
    let base = json!({
        "id": "s1",
        "title": "Claude",
        "order": 0,
        "projectPath": "/p",
        "refId": "claude",
        "kind": "agent",
        "cwd": "/p",
        "createdAt": "2026-07-21T00:00:00.000Z"
    });
    let parsed = session(with(base.clone(), json!({ "accountId": "acct-A" })));
    assert_eq!(parsed.sessions[0].account_id.as_deref(), Some("acct-A"));
    // Absent accountId (System/host-identity sessions and legacy records) stays absent.
    assert_eq!(session(base).sessions[0].account_id, None);
}

/// sessionRecordSchema keeps a workflow owner and drops a malformed one, never the record
#[test]
fn session_record_keeps_a_workflow_owner_and_drops_a_malformed_one() {
    let base = json!({
        "id": "c1",
        "title": "Claude",
        "order": 0,
        "projectPath": "/p",
        "refId": "claude",
        "kind": "agent-chat",
        "cwd": "/p",
        "createdAt": "2026-09-28T00:00:00.000Z",
        "chat": { "threadId": "c1", "accountId": "", "home": "system", "lastSeq": 0 }
    });
    let owned = |owner: Value| session(with(base.clone(), json!({ "owner": owner })));
    let owner = json!({ "kind": "workflow", "workflowId": "w1", "runId": "r1", "nodeId": "n1" });
    same(&owned(owner.clone()).sessions[0].owner, owner.clone());
    // Absent: no key at all, so a re-written record stays byte-identical to an old one.
    assert!(plain(&session(base.clone()).sessions[0]).get("owner").is_none());
    for bad in [
        with(owner.clone(), json!({ "kind": "cron" })),
        with(owner.clone(), json!({ "runId": "" })),
        with(owner.clone(), json!({ "nodeId": "   " })),
        with(owner.clone(), json!({ "workflowId": "x".repeat(201) })),
        json!("workflow"),
        Value::Null,
    ] {
        let parsed = owned(bad.clone());
        assert_eq!(parsed.sessions.len(), 1, "record survives {bad}");
        assert_eq!(parsed.sessions[0].owner, None);
        assert_eq!(parsed.sessions[0].chat.as_ref().unwrap().thread_id, "c1");
    }
    // The Knowledge Graph indexer's worker chats: kept, extra keys stripped; a blank run id dropped.
    let knowledge = owned(json!({ "kind": "knowledge-indexer", "runId": "kr1", "stray": 1 }));
    same(&knowledge.sessions[0].owner, json!({ "kind": "knowledge-indexer", "runId": "kr1" }));
    let blank = owned(json!({ "kind": "knowledge-indexer", "runId": " " }));
    assert_eq!(blank.sessions.len(), 1);
    assert_eq!(blank.sessions[0].owner, None);
}

/// assertInsideFsRoot takes a dangling symlink for the path it names
#[rt::test]
async fn assert_inside_fs_root_takes_a_dangling_symlink_for_the_path_it_names() {
    let temp = rt::testing::temp_dir("fsroot-");
    let dir = rt::fs::realpath(temp.path()).await.unwrap();
    let root = format!("{dir}/root");
    let ws = format!("{root}/ws");
    rt::fs::mkdir(&ws, MkdirOptions { recursive: true, ..Default::default() }).await.unwrap();
    for (link, name) in [(format!("{dir}/outside.txt").as_str(), "out"), ("out", "chain"), ("../missing", "in"), ("loop", "loop")] {
        rt::fs::symlink(link, &format!("{ws}/{name}")).await.unwrap();
    }
    assert_eq!(assert_inside_fs_root(&root, &format!("{ws}/in")).await.unwrap(), format!("{root}/missing"));
    assert_eq!(assert_inside_fs_root(&root, &format!("{ws}/in/new")).await.unwrap(), format!("{root}/missing/new"));
    for name in ["out", "chain", "out/new", "loop"] {
        let error = assert_inside_fs_root(&root, &format!("{ws}/{name}")).await.unwrap_err();
        assert!(error.downcast_ref::<FsSandboxError>().is_some(), "{name}: {error}");
    }
}

// The head's `resumeGoalAfterRestart`

fn persisted_head() -> Value {
    json!({
        "id": "t1",
        "projectPath": "/w/p",
        "cwd": "/w/p",
        "title": "Chat",
        "adapter": "codex",
        "refId": "codex",
        "accountId": "acc1",
        "home": "account",
        "modelSelection": { "model": "gpt-5" },
        "runtimeMode": "approval-required",
        "session": { "status": "ready", "activeTurnId": null, "resumeCursor": { "threadId": "p1" } },
        "turnCount": 2,
        "seq": 40,
        "createdAt": "2026-09-24T00:00:00.000Z",
        "updatedAt": "2026-09-24T00:05:00.000Z"
    })
}
/// The head with `fields` over it.
#[track_caller]
fn head(fields: Value) -> AgentThreadHead {
    parse_agent_thread_head(&with(persisted_head(), fields.clone())).unwrap_or_else(|| panic!("unreadable with {fields}"))
}

/// legacy proxy-home tabs and thread heads remain readable after launcher retirement
#[test]
fn legacy_proxy_home_tabs_and_heads_remain_readable() {
    let tabs = session(json!({
        "id": "t1",
        "title": "Saved proxy conversation",
        "order": 0,
        "projectPath": "/w/p",
        "refId": "claudex",
        "kind": "agent-chat",
        "cwd": "/w/p",
        "createdAt": "2026-09-24T00:00:00.000Z",
        "chat": { "threadId": "t1", "accountId": "", "home": "cliproxy", "lastSeq": 40 }
    }));
    assert_eq!(tabs.sessions.len(), 1);
    assert_eq!((tabs.sessions[0].id.as_str(), tabs.sessions[0].ref_id.as_str()), ("t1", "claudex"));
    same(&tabs.sessions[0].chat, json!({ "threadId": "t1", "accountId": "", "home": "system", "lastSeq": 40 }));

    let head = head(json!({
        "adapter": "claude",
        "refId": "claudex",
        "accountId": "",
        "home": "cliproxy",
        "session": { "status": "ready", "activeTurnId": null, "resumeCursor": { "threadId": "t1", "resume": "provider-session" } }
    }));
    assert_eq!(head.id, "t1");
    assert_eq!(head.ref_id, "claudex");
    assert_eq!(head.home, AgentChatHome::System);
    assert_eq!(head.seq, 40);
    assert_eq!(head.session.resume_cursor, Some(json!({ "threadId": "t1", "resume": "provider-session" })));
}

/// a head written before goals — no marker — still parses, and says no
#[test]
fn a_head_written_before_goals_still_parses_and_says_no() {
    let parsed = head(json!({}));
    assert_eq!(parsed.resume_goal_after_restart, None);
    assert!(plain(&parsed).get("resumeGoalAfterRestart").is_none());
}

/// a malformed goal-resume marker is dropped, never the whole head
#[test]
fn a_malformed_goal_resume_marker_is_dropped() {
    for value in [json!(false), json!("yes"), json!(1), Value::Null, json!({ "turnId": "x" })] {
        assert_eq!(head(json!({ "resumeGoalAfterRestart": value })).resume_goal_after_restart, None, "{value}");
    }
}

/// a head without the goal-hold marker says no, and writes none back
#[test]
fn a_head_without_the_goal_hold_marker_says_no() {
    let parsed = head(json!({}));
    assert_eq!(parsed.goal_held_for_handover, None);
    assert!(plain(&parsed).get("goalHeldForHandover").is_none());
}

/// a malformed goal-hold marker is dropped, never the whole head
#[test]
fn a_malformed_goal_hold_marker_is_dropped() {
    for value in [json!(false), json!("yes"), json!(1), Value::Null, json!({ "held": true })] {
        let parsed = head(json!({ "goalHeldForHandover": value }));
        assert_eq!(parsed.goal_held_for_handover, None, "{value}");
        assert_eq!(parsed.id, "t1", "the rest of the head is untouched");
    }
}

// The continuation marker's stamp (`markedAt`)

/// a stamped continuation marker survives beside both goal marks
#[test]
fn a_stamped_continuation_marker_survives_beside_both_goal_marks() {
    let marker = json!({ "turnId": "turn-7", "prepared": true, "markedAt": "2026-09-27T08:00:00.000Z" });
    let parsed = head(json!({ "continueAfterRestart": marker, "resumeGoalAfterRestart": true, "goalHeldForHandover": true }));
    // A zod object drops a key it does not list: a stamp lost here would make every marker read as an older host's.
    same(&parsed.continue_after_restart, marker);
    assert_eq!(parsed.resume_goal_after_restart, Some(true));
    assert_eq!(parsed.goal_held_for_handover, Some(true));
}

// Crash-safe resume (`crashAttempt`, `crashResumedTurn`)

/// crash-resume counts survive on the marker and the head
#[test]
fn crash_resume_counts_survive_on_the_marker_and_the_head() {
    let marker = json!({ "turnId": "turn-7", "prepared": true, "markedAt": "2026-10-23T08:00:00.000Z", "crashAttempt": 2 });
    let parsed = head(json!({ "continueAfterRestart": marker, "crashResumedTurn": { "turnId": "turn-8", "attempt": 1 } }));
    // A dropped count would let a crashing turn loop.
    same(&parsed.continue_after_restart, marker);
    same(&parsed.crash_resumed_turn, json!({ "turnId": "turn-8", "attempt": 1 }));
}

/// a pending wake survives on the head; a bad one reads as none, a bad task is dropped
#[test]
fn a_pending_wake_survives_on_the_head() {
    let pending_wake = json!({
        "since": "2026-10-23T09:20:10.905Z",
        "tasks": [{
            "taskId": "a848b4c83033e0f67",
            "status": "completed",
            "completedAt": "2026-10-23T09:20:10.905Z",
            "title": "Fix: revocable auth sessions",
            "taskType": "local_agent",
            "result": "All four items (A to D) are fixed and committed.",
            "outputFile": "/tmp/tasks/a848b4c83033e0f67.output"
        }],
        "prepared": true,
        "attempt": 1
    });
    // A dropped mark would lose the finished task's result.
    same(&head(json!({ "pendingWake": pending_wake })).pending_wake, pending_wake.clone());

    let tasks = json!([{ "status": "completed" }, pending_wake["tasks"][0]]);
    let mixed = head(json!({ "pendingWake": { "since": "2026-10-23T09:20:10.905Z", "tasks": tasks, "attempt": "x" } })).pending_wake.unwrap();
    same(&mixed.tasks, pending_wake["tasks"].clone());
    assert_eq!(mixed.attempt, None);
    for value in [Value::Null, json!(7), json!({ "tasks": [] }), json!({ "since": 3, "tasks": [] })] {
        assert_eq!(head(json!({ "pendingWake": value })).pending_wake, None, "{value}");
    }
}

/// a malformed crash-resume count reads as none, never an unreadable head
#[test]
fn a_malformed_crash_resume_count_reads_as_none() {
    for value in [json!(0), json!(-1), json!(1.5), json!("2"), Value::Null, json!({ "n": 2 })] {
        let parsed = head(json!({
            "continueAfterRestart": { "turnId": "turn-7", "prepared": true, "crashAttempt": value },
            "crashResumedTurn": { "turnId": "turn-8", "attempt": value }
        }));
        same(&plain(&parsed.continue_after_restart), json!({ "turnId": "turn-7", "prepared": true }));
        assert_eq!(parsed.crash_resumed_turn, None, "{value}");
        assert_eq!(parsed.id, "t1");
    }
}

/// a malformed continuation stamp reads as unstamped — an older host's marker — never an unreadable head
#[test]
fn a_malformed_continuation_stamp_reads_as_unstamped() {
    for value in [json!(7), Value::Null, json!(true), json!({ "at": "2026-09-27T08:00:00.000Z" }), json!(["2026-09-27T08:00:00.000Z"])] {
        let parsed = head(json!({
            "continueAfterRestart": { "turnId": "turn-7", "prepared": true, "markedAt": value },
            "goalHeldForHandover": true
        }));
        let marker = parsed.continue_after_restart.unwrap();
        assert_eq!(marker.turn_id, "turn-7", "{value}");
        assert_eq!(marker.prepared, Some(true), "{value}");
        assert_eq!(marker.marked_at, None, "{value}");
        // Written back unstamped.
        same(&plain(&marker), json!({ "turnId": "turn-7", "prepared": true }));
        assert_eq!(parsed.goal_held_for_handover, Some(true), "the rest of the head is untouched");
        assert_eq!(parsed.id, "t1");
    }
}

/// daily log files: a day's first file, its later parts, and parsing them back
#[test]
fn daily_log_files() {
    let day = Date::local(2026, 9, 5, 23, 59, 0, 0);
    assert_eq!(daily_log_file("/logs", &day, 0), "/logs/2026-10-05.log");
    assert_eq!(daily_log_file("/logs", &day, 2), "/logs/2026-10-05.2.log");
    let day = || "2026-10-05".to_string();
    assert_eq!(parse_daily_log_file_name("2026-10-05.log"), Some(DailyLogFileName { day: day(), part: 0 }));
    assert_eq!(parse_daily_log_file_name("2026-10-05.12.log"), Some(DailyLogFileName { day: day(), part: 12 }));
    for other in ["2026-10-05.0.log", "2026-10-5.log", "daemon.log", "2026-10-05.log.gz", "event-loop.ndjson"] {
        assert_eq!(parse_daily_log_file_name(other), None, "{other}");
    }
}

/// Claude stream timeout defaults to 30 minutes and accepts only whole minutes from 1 to 30
#[test]
fn claude_stream_timeout_defaults_to_30_minutes() {
    let minutes = |value: Value| parse_app_config(&json!({ "agents": { "claudeTimeoutMinutes": value } })).map(|c| c.agents.claude_timeout_minutes);
    assert_eq!(parse_app_config(&json!({})).unwrap().agents.claude_timeout_minutes, 30);
    for value in [1, 30] {
        assert_eq!(minutes(json!(value)).unwrap(), value);
    }
    for value in [json!(0), json!(31), json!(2.5), json!("30")] {
        assert!(minutes(value.clone()).is_err(), "{value}");
    }
}
