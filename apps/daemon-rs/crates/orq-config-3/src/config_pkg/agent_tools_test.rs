//! Port of packages/config/src/agent-tools.test.ts: `agent-tools.json`'s tolerant read and rewrite (older builds' toolset switches
//! kept verbatim but never read), version refusal and `find_grant`'s rules.
use super::test_support::{same, with};
use super::*;
use rt::json::{self, Value};
use rt::re;
use serde_json::json;
use std::rc::Rc;

const P: &str = "/w/ws/app";

/// A file as an older build (with toolset switches) wrote it.
fn legacy() -> Value {
    json!({
        "version": 1,
        "revision": 4,
        "enabled": false,
        "futureSetting": { "a": 1 },
        "toolsets": {
            "defaults": { "notes": { "claude": true, "future-agent": false }, "reads": { "codex": "on" }, "future-toolset": { "codex": true } },
            "threads": { "t1": { "desktops": true }, "t2": { "notes": false } },
            "perProject": { "/x": {} }
        },
        "toolsetDeclines": { "t1": { "notes": "2026-10-15T10:00:00.000Z" }, "t3": 17 },
        "grants": [
            { "id": "g1", "family": "desktops", "scope": "project", "projectPath": P, "createdAt": "x", "note": "kept" },
            { "id": "g2", "family": "telepathy", "scope": "galaxy", "projectPath": P, "createdAt": "x" },
            { "id": "g3", "family": "desktops", "scope": "chat", "threadId": "t1", "projectPath": P, "createdAt": "y" },
            { "id": "", "family": "desktops" },
            "garbage"
        ]
    })
}
#[track_caller]
fn read(raw: Value) -> AgentToolsFile {
    parse_agent_tools_file(&raw).unwrap()
}
fn rewritten(file: &AgentToolsFile) -> Value {
    json::parse(&serialize_agent_tools_file(file)).unwrap()
}
fn ids(file: &AgentToolsFile) -> Vec<&str> {
    file.grants.iter().map(|grant| grant.id.as_str()).collect()
}
/// A full-access call of chat `t` in project `P`.
fn query(family: &str) -> AgentToolGrantQuery {
    AgentToolGrantQuery {
        family: family.into(),
        caller_runtime_mode: "full-access".into(),
        thread_id: "t".into(),
        project_path: P.into(),
        projects: vec![P.into()],
        ..Default::default()
    }
}
fn found<'a>(file: &'a AgentToolsFile, query: &AgentToolGrantQuery) -> Option<&'a str> {
    find_grant(file, query).map(|grant| grant.id.as_str())
}

/// an older build's file round-trips: its toolset switches, unknown keys and grant families survive a rewrite untouched
#[test]
fn an_older_builds_file_round_trips() {
    let file = read(legacy());
    assert_eq!(ids(&file), ["g1", "g2", "g3"]);
    assert_eq!(file.grants[0].extra["note"], "kept");
    assert_eq!(file.unreadable_grants, [json!({ "id": "", "family": "desktops" }), json!("garbage")]);
    // Never interpreted: kept as found, whatever they hold (a newer or older build's values alike).
    let mut extra = legacy();
    extra.as_object_mut().unwrap().retain(|key, _| key != "version" && key != "grants");
    same(&file.extra, extra);
    same(&rewritten(&file), legacy());
}

/// grants keep working beside the legacy switches: a grant added and one revoked leave them untouched
#[test]
fn grants_keep_working_beside_the_legacy_switches() {
    let file = read(legacy());
    let mut changed = file.clone();
    changed.grants.retain(|grant| grant.id != "g1");
    let added = json!({ "id": "g4", "family": "desktops", "scope": "chat", "threadId": "t9", "projectPath": P, "createdAt": "z" });
    changed.grants.push(json::from_value(added).unwrap());
    let written = rewritten(&changed);
    same(&written["toolsets"], legacy()["toolsets"].clone());
    same(&written["toolsetDeclines"], legacy()["toolsetDeclines"].clone());
    assert_eq!(written["enabled"], false);
    assert_eq!(written["revision"], 4);
    let q = AgentToolGrantQuery { thread_id: "t9".into(), ..query("desktops") };
    assert_eq!(found(&read(written), &q), Some("g4"));
    // `enabled: false` (an older build's master switch) changes nothing for grants.
    assert_eq!(found(&file, &AgentToolGrantQuery { thread_id: "other".into(), ..q }), Some("g1"));
}

/// missing fields read as defaults; a fresh file holds grants only
#[test]
fn missing_fields_read_as_defaults() {
    assert!(read(json!({})).grants.is_empty());
    same(&rewritten(&create_default_agent_tools_file()), json!({ "version": 1, "grants": [] }));
}

/// removing a thread drops its chat grants and its legacy rows — nothing else
#[test]
fn removing_a_thread_drops_its_chat_grants_and_its_legacy_rows() {
    let file = Rc::new(read(legacy()));
    let after = remove_thread_from_agent_tools(&file, "t1");
    assert_eq!(ids(&after), ["g1", "g2"]);
    let written = rewritten(&after);
    same(&written["toolsets"], with(legacy()["toolsets"].clone(), json!({ "threads": { "t2": { "notes": false } } })));
    same(&written["toolsetDeclines"], json!({ "t3": 17 }));
    same(&written["futureSetting"], legacy()["futureSetting"].clone());
    // The input is not changed.
    same(&file.extra.as_ref().unwrap()["toolsets"], legacy()["toolsets"].clone());
    // Nothing of the thread in the file: the same object (the store writes nothing).
    assert!(Rc::ptr_eq(&remove_thread_from_agent_tools(&after, "t1"), &after));
    assert!(remove_thread_from_agent_tools(&Rc::new(create_default_agent_tools_file()), "t1").grants.is_empty());
    // Unreadable legacy shapes are left alone.
    let odd = Rc::new(read(json!({ "toolsets": "x", "toolsetDeclines": [1] })));
    assert!(Rc::ptr_eq(&remove_thread_from_agent_tools(&odd, "t1"), &odd));
}

/// anything that is not a version-1 file throws, so the daemon moves it aside and grants read as none
#[test]
fn anything_that_is_not_a_version_1_file_throws() {
    for bad in [Value::Null, json!([]), json!("x"), json!({ "version": 2 }), json!({ "grants": {} })] {
        let error = parse_agent_tools_file(&bad).unwrap_err();
        assert!(re!("agent-tools").test(error.message()), "{bad}");
    }
    // Legacy keys are no longer read, so their shape no longer matters.
    same(&read(json!({ "toolsets": [] })).extra, json!({ "toolsets": [] }));
    assert!(create_default_agent_tools_file().grants.is_empty());
}

/// findGrant: only full-access, non workflow-owned callers; chat grants of that chat; project grants of that project
#[test]
fn find_grant_only_full_access_non_workflow_owned_callers() {
    let file = read(json!({ "grants": [
        { "id": "chat-desk", "family": "desktops", "scope": "chat", "threadId": "t", "projectPath": P, "createdAt": "1" },
        { "id": "proj-desk", "family": "desktops", "scope": "project", "projectPath": "/w/ws/other", "createdAt": "2" },
        { "id": "prompts", "family": "saved-prompts", "scope": "project", "projectPath": P, "createdAt": "3" },
        { "id": "profile", "family": "agent-profile", "scope": "chat", "threadId": "t", "projectPath": P, "createdAt": "4" },
        { "id": "secrets", "family": "workflow-secrets", "scope": "chat", "threadId": "t", "projectPath": P, "createdAt": "5" }
    ] }));
    let q = || query("desktops");
    let other = || vec!["/w/ws/other".to_string()];
    assert_eq!(found(&file, &q()), Some("chat-desk"));
    assert_eq!(found(&file, &AgentToolGrantQuery { thread_id: "u".into(), ..q() }), None, "another chat's grant");
    let elsewhere = AgentToolGrantQuery { thread_id: "u".into(), project_path: "/w/ws/other".into(), projects: other(), ..q() };
    assert_eq!(found(&file, &elsewhere), Some("proj-desk"));
    for mode in ["approval-required", "auto-accept-edits", "auto"] {
        assert_eq!(found(&file, &AgentToolGrantQuery { caller_runtime_mode: mode.into(), ..q() }), None, "{mode}");
    }
    assert_eq!(found(&file, &AgentToolGrantQuery { workflow_owned: true, ..q() }), None);
    let across = AgentToolGrantQuery { projects: vec![P.into(), "/w/ws/other".into()], ..q() };
    assert_eq!(found(&file, &across), None, "cross-project Admin");
    assert_eq!(found(&file, &AgentToolGrantQuery { pending_projects: Some(1), ..q() }), None, "a temp project");
    let workspace = AgentToolGrantQuery { workspace_targets: Some(1), ..q() };
    assert_eq!(found(&file, &workspace), None, "a workspace-level target (outside the project)");
    let no_project = AgentToolGrantQuery { project_path: String::new(), projects: vec![], ..q() };
    assert_eq!(found(&file, &no_project), None, "a chat with no project");
    assert_eq!(found(&file, &query("saved-prompts")), None, "saved-prompts grants are chat-only: a project record is never honoured");
    assert_eq!(found(&file, &query("agent-profile")), None, "never grantable, whatever the file says");
    assert_eq!(found(&file, &query("workflow-secrets")), None);
}

/// findGrant: workflows grants cover only the workflows recorded in that chat — never a create or a referenced prompt
#[test]
fn find_grant_workflows_grants_cover_only_the_recorded_workflows() {
    let file = read(json!({ "grants": [
        { "id": "wf", "family": "workflows", "scope": "chat", "threadId": "t", "projectPath": P, "workflowIds": ["wf_1"], "createdAt": "1" }
    ] }));
    let of = |id: &str| AgentToolGrantQuery { workflow_id: Some(id.into()), ..query("workflows") };
    assert_eq!(found(&file, &of("wf_1")), Some("wf"));
    assert_eq!(found(&file, &of("wf_2")), None, "a workflow not approved in the chat");
    assert_eq!(found(&file, &query("workflows")), None, "a create");
    assert_eq!(found(&file, &AgentToolGrantQuery { workflow_referenced_prompt: Some(true), ..of("wf_1") }), None);
    let union = AgentToolGrantQuery { projects: vec![P.into(), "/w/ws/b".into()], ..of("wf_1") };
    assert_eq!(found(&file, &union), None, "a union reaching another project");
}

/// findGrant: a cross-project grant covers its one target project
#[test]
fn find_grant_a_cross_project_grant_covers_its_one_target_project() {
    let grant = json!({
        "id": "x", "family": "cross-project", "scope": "chat", "threadId": "t", "projectPath": P,
        "targetProjectPath": "/w/other/app", "createdAt": "1"
    });
    let file = read(json!({ "grants": [grant] }));
    let to = |target: Option<&str>| AgentToolGrantQuery {
        projects: vec!["/w/other/app".into()],
        target_project_path: target.map(str::to_owned),
        ..query("cross-project")
    };
    assert_eq!(found(&file, &to(Some("/w/other/app"))), Some("x"));
    assert_eq!(found(&file, &to(Some("/w/other/b"))), None);
    assert_eq!(found(&file, &to(None)), None);
}
