//! Port of packages/config/src/continue-after-restart.test.ts
use super::test_support::{same, with};
use super::*;
use rt::json::Value;
use serde_json::json;

/// is on by default; a stored false stays off; the project's own choice wins over either
#[test]
fn is_on_by_default_and_the_projects_own_choice_wins() {
    let prefs = |agents: Value| parse_app_config(&json!({ "agents": agents })).unwrap().agents;
    let fresh = parse_app_config(&json!({})).unwrap().agents;
    assert!(continue_threads_for_project(&fresh, "/w/p"));
    assert!(!continue_threads_for_project(&prefs(json!({ "continueThreadsAfterRestart": false })), "/w/p"));
    let pinned = prefs(json!({ "continueThreadsAfterRestart": false, "continueThreadsByProject": { "/w/p": true, "/w/q": false } }));
    assert!(continue_threads_for_project(&pinned, "/w/p"));
    assert!(!continue_threads_for_project(&AgentPrefs { continue_threads_after_restart: true, ..pinned }, "/w/q"));
}

fn head(fields: Value) -> AgentThreadHead {
    let head = json!({
        "id": "t",
        "projectPath": "/p",
        "cwd": "/p",
        "title": "x",
        "adapter": "claude",
        "refId": "claude",
        "accountId": "",
        "home": "system",
        "modelSelection": { "model": "m" },
        "runtimeMode": "auto",
        "session": { "status": "stopped" },
        "createdAt": "t",
        "updatedAt": "t"
    });
    AGENT_THREAD_HEAD_SCHEMA.parse_as(&with(head, fields)).unwrap()
}

/// reads an older host's marker, and a revival marker, keeping what it records
#[test]
fn reads_an_older_hosts_marker_and_a_revival_marker() {
    let older = json!({ "turnId": "turn-1", "markedAt": "m" });
    same(&head(json!({ "continueAfterRestart": older })).continue_after_restart, older);
    let revival = json!({
        "turnId": "turn-1",
        "markedAt": "m",
        "revival": true,
        "stoppedWork": [{ "name": "Review", "kind": "subagent" }],
        "moreStoppedWork": 2,
        "requestCancelled": true
    });
    same(&head(json!({ "continueAfterRestart": revival })).continue_after_restart, revival);
}

/// a malformed new field reads as none, never as a thread nothing can read
#[test]
fn a_malformed_new_field_reads_as_none() {
    let parsed = head(json!({
        "continueAfterRestart": {
            "turnId": "turn-1",
            "revival": "yes",
            "stoppedWork": [{ "name": "ok", "kind": "background" }, { "name": 3 }],
            "moreStoppedWork": -1
        },
        "backgroundWorkLive": "maybe",
        "autoContinues": [{ "turnId": "turn-2", "at": "a" }, "junk"]
    }));
    same(&parsed.continue_after_restart, json!({ "turnId": "turn-1", "stoppedWork": [{ "name": "ok", "kind": "background" }] }));
    assert_eq!(parsed.background_work_live, None);
    same(&parsed.auto_continues, json!([{ "turnId": "turn-2", "at": "a" }]));
}
