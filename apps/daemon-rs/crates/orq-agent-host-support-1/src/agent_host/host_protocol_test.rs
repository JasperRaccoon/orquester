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
fn an_odd_entry_of_a_health_list_is_dropped_alone() {
    let health: AgentHostHealthResponse = serde_json::from_value(json!({
        "activeTurnThreadIds": ["a", 7, "b"], "liveThreadIds": "x", "backgroundWorkThreadIds": [null, "c"], "ownedThreadIds": {},
        "pendingWakes": [{ "threadId": "w" }, "?"],
        "backgroundTasks": [{ "threadId": "t", "taskId": "1", "kind": "newer" }, { "threadId": "t", "taskId": "2", "kind": "agent", "title": 5 }]
    }))
    .unwrap();
    let ids = |list: &[&str]| list.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
    assert_eq!((health.active_turn_thread_ids, health.live_thread_ids), (ids(&["a", "b"]), vec![]), "a running turn never goes unseen");
    assert_eq!((health.background_work_thread_ids, health.owned_thread_ids), (Some(ids(&["c"])), None));
    assert_eq!(health.pending_wakes, Some(vec![AgentHostPendingWake { thread_id: "w".to_owned(), since: String::new() }]));
    let tasks = health.background_tasks.unwrap();
    assert_eq!(tasks.iter().map(|task| (task.task_id.as_str(), &task.title)).collect::<Vec<_>>(), [("2", &None)]);
}

#[test]
fn a_box_with_missing_details_reads_and_one_of_an_unknown_system_does_not() {
    let read = |sys: Value, paths: Value| {
        let body = json!({ "box": { "boxId": "b", "socketPath": "/s", "sys": sys, "paths": paths, "tooling": { "env": { "A": "1", "B": 2 } } } });
        serde_json::from_value::<CreateHostThreadRequest>(body).unwrap().fields.box_.unwrap()
    };
    let linux = json!({ "os": "linux", "arch": "arm64", "home": "/root", "agentPath": "/orq-agent" });
    let box_ = read(linux.clone(), json!({ "kind": "identity" }));
    assert_eq!((box_.sys.shell.as_str(), box_.tooling.env), ("/bin/sh", IndexMap::from([("A".to_owned(), "1".to_owned())])));
    let windows = read(json!({ "os": "win32", "arch": "x64", "shell": "cmd.exe" }), json!({ "kind": "windows-prefix" }));
    assert_eq!((windows.sys.shell.as_str(), windows.paths), ("cmd.exe", BoxPathMap::WindowsPrefix { prefix: "C:\\orq".to_owned() }));

    let unreadable = HostThreadBox::default();
    assert_eq!(read(json!({ "os": "freebsd", "arch": "x64", "home": "/root", "agentPath": "/a" }), json!({ "kind": "identity" })), unreadable);
    assert_eq!(read(linux, json!({ "kind": "future" })), unreadable);
}

#[test]
fn a_box_sync_body_is_tagged_by_its_op() {
    let body = json!({ "op": "turnEnded", "boxId": "b", "threadId": "t" });
    let request: BoxSyncRequest = serde_json::from_value(body.clone()).unwrap();
    assert_eq!((request.op(), request.box_id()), ("turnEnded", "b"));
    assert_eq!(serde_json::to_value(&request).unwrap(), body);
}
