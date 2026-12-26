//! The tolerant reads and the flat shape of the daemon ↔ host bodies (no TS test covers the casts they stand for).
use super::*;
use serde_json::json;

#[test]
fn a_create_body_is_one_flat_object_and_round_trips() {
    let body = json!({
        "threadId": "t1", "projectPath": "/w/p", "cwd": "/w/p", "title": "T", "refId": "claude", "accountId": "", "home": "system",
        "modelSelection": { "model": "m" }, "launchEnv": { "A": "1" }, "profileId": "p",
        "profile": { "profileId": "p", "revision": "r", "preparedDir": "/d" }
    });
    let request: CreateHostThreadRequest = serde_json::from_value(body.clone()).unwrap();
    assert_eq!((request.thread_id.as_str(), request.home), ("t1", Some(AccountHomeKind::System)));
    assert_eq!(serde_json::to_value(&request).unwrap(), body);
}

#[test]
fn an_unreadable_field_never_fails_the_body_nor_passes_for_an_absent_one_where_that_matters() {
    let request: CreateHostThreadRequest = serde_json::from_value(json!({
        "threadId": 7, "home": "elsewhere", "launchEnv": { "A": "1", "B": 2 }, "box": { "boxId": "b" }, "profile": "p", "profileId": 3, "resume": {}
    }))
    .unwrap();
    assert_eq!((request.thread_id.as_str(), request.home), ("", None));
    assert_eq!(request.launch_env, Some(IndexMap::from([("A".to_owned(), "1".to_owned())])));
    assert_eq!(request.box_, Some(HostThreadBox::default()));
    assert_eq!((request.profile.clone(), request.profile_id.clone()), (Some(Some(HostThreadProfile::default())), Some(Some(String::new()))));
    assert_eq!(request.resume, Some(HostThreadResume::default()));

    let fork: ForkHostThreadRequest = serde_json::from_value(json!({ "threadId": "c", "profile": null, "continuation": {} })).unwrap();
    assert_eq!((fork.profile.clone(), fork.profile_id.clone(), fork.continuation.clone()), (Some(None), None, Some(ForkContinuation::default())));
}

#[test]
fn an_older_or_odd_health_answer_still_reads() {
    let health: AgentHostHealthResponse = serde_json::from_value(
        json!({ "ok": true, "protocolVersion": 1, "hostInstanceId": "h", "pid": "x", "codeStamp": null, "capabilities": { "retire": 1, "boxes": "1" } }),
    )
    .unwrap();
    assert_eq!((health.protocol_version, health.pid, health.code_stamp.clone(), health.pending_wakes.clone()), (1, 0, Some(None), None));
    assert!(agent_host_supports(Some(&health), AgentHostCapability::Retire, 1));
    assert!(!agent_host_supports(Some(&health), AgentHostCapability::Retire, 2));
    assert!(!agent_host_supports(Some(&health), AgentHostCapability::Boxes, 1));
    assert!(!agent_host_supports(None, AgentHostCapability::Retire, 1));
}

#[test]
fn a_box_sync_body_is_tagged_by_its_op() {
    let body = json!({ "op": "turnEnded", "boxId": "b", "threadId": "t" });
    let request: BoxSyncRequest = serde_json::from_value(body.clone()).unwrap();
    assert_eq!((request.op(), request.box_id()), ("turnEnded", "b"));
    assert_eq!(serde_json::to_value(&request).unwrap(), body);
}
