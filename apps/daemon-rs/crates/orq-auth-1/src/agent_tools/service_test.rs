//! Port of apps/daemon/src/agent-tools/service.test.ts
use super::*;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::cell::Cell;

fn now() -> i64 {
    date::parse_ms("2026-10-15T10:00:00.000Z").unwrap()
}

#[derive(Default)]
struct Warnings(RefCell<Vec<String>>);
impl Logger for Warnings {
    fn warn(&self, line: &str) {
        self.0.borrow_mut().push(line.into());
    }
    fn error(&self, line: &str) {
        self.0.borrow_mut().push(line.into());
    }
}

struct Harness {
    dir: TempDir,
    file: String,
    service: Rc<AgentToolsService>,
    published: Rc<RefCell<Vec<AgentToolsChangedPayload>>>,
    warnings: Rc<Warnings>,
    time: Rc<Cell<i64>>,
}
impl Harness {
    fn advance(&self, ms: i64) {
        self.time.set(self.time.get() + ms);
    }
    async fn disk(&self) -> Value {
        self.service.flush().await;
        json::parse(&fs::read_file_to_string(&self.file).await.unwrap()).unwrap()
    }
    /// The files beside the store's.
    async fn files(&self) -> Vec<String> {
        fs::readdir(self.dir.path()).await.unwrap()
    }
    fn add(&self, grant: NewAgentToolGrant) -> String {
        self.service.add_grant(&grant, None).unwrap()
    }
    fn found(&self, query: AgentToolGrantQuery) -> Option<String> {
        self.service.find_grant(&query).map(|grant| grant.id)
    }
}

async fn harness(contents: Option<&str>) -> Harness {
    harness_with(contents, None).await
}

async fn harness_with(contents: Option<&str>, project_exists: Option<Rc<dyn Fn(&str) -> bool>>) -> Harness {
    let dir = temp_dir("orq-agent-tools-");
    let file = dir.join("agent-tools.json");
    if let Some(contents) = contents {
        fs::write_file(&file, contents).await.unwrap();
    }
    let time = Rc::new(Cell::new(now()));
    let published: Rc<RefCell<Vec<AgentToolsChangedPayload>>> = Rc::default();
    let warnings = Rc::new(Warnings::default());
    let n = Cell::new(0);
    let (clock, publishing) = (time.clone(), published.clone());
    let service = AgentToolsService::new(AgentToolsServiceOptions {
        file: file.clone(),
        publish: Some(Rc::new(move |payload| publishing.borrow_mut().push(payload))),
        project_exists,
        now: Some(Rc::new(move || clock.get())),
        new_id: Some(Rc::new(move || {
            n.set(n.get() + 1);
            format!("g{}", n.get())
        })),
        logger: Some(warnings.clone()),
    });
    service.load().await;
    Harness { dir, file, service, published, warnings, time }
}

/// A full-access call of `t1` in its own project.
fn query(family: &str) -> AgentToolGrantQuery {
    AgentToolGrantQuery {
        family: family.into(),
        caller_runtime_mode: "full-access".into(),
        thread_id: "t1".into(),
        project_path: "/w/ws/p".into(),
        projects: vec!["/w/ws/p".into()],
        ..Default::default()
    }
}

fn run_of(workflow_id: &str) -> AgentToolGrantQuery {
    AgentToolGrantQuery { workflow_id: Some(workflow_id.into()), ..query("workflows") }
}

fn grant(family: &str, scope: GrantScope, thread_id: &str) -> NewAgentToolGrant {
    NewAgentToolGrant {
        family: family.into(),
        scope,
        project_path: "/w/ws/p".into(),
        thread_id: thread_id.into(),
        target_project_path: None,
        workflow_id: None,
    }
}

fn refusal(error: rt::Error) -> AgentToolsError {
    error.downcast_ref::<AgentToolsError>().cloned().expect("an AgentToolsError")
}

/// a missing file is the defaults (nothing written); the settings view is the grants alone
#[rt::test]
async fn a_missing_file_is_the_defaults() {
    let h = harness(None).await;
    let info = AgentToolsThreadInfo { agent: AgentAdapterId::Codex, project_path: "/w/ws/p".into(), workflow_owned: false };
    assert_eq!(json::to_value(&h.service.settings_view()), json!({ "grants": [] }));
    let view = json!({ "threadId": "t1", "agent": "codex", "workflowOwned": false, "grants": [] });
    assert_eq!(json::to_value(&h.service.thread_view("t1", &info)), view);
    assert!(h.files().await.is_empty());
}

/// an older build's file: its toolset switches are never read and survive every rewrite untouched; grants work beside them
#[rt::test]
async fn an_older_builds_file() {
    let raw = json!({
        "version": 1,
        "revision": 7,
        "enabled": false,
        "futureTopLevel": { "keep": true },
        "toolsets": {
            "defaults": { "notes": { "claude": true, "robot": true }, "future-toolset": { "claude": true } },
            "threads": { "t1": { "workflow-authoring": true, "future-toolset": false }, "t2": { "notes": false } },
            "futureMatrix": 1
        },
        "toolsetDeclines": { "t1": { "desktops": "2026-10-15T09:50:00.000Z" } },
        "grants": [
            { "id": "g-old", "family": "desktops", "scope": "project", "projectPath": "/w/ws/p", "createdAt": "2026-10-01T00:00:00.000Z", "futureField": "x" },
            { "id": "g-new", "family": "future-family", "scope": "chat", "projectPath": "/w/ws/p", "threadId": "t1", "createdAt": "2026-10-01T00:00:00.000Z" },
            { "id": 42, "junk": true }
        ]
    });
    let h = harness(Some(&json::stringify(&raw))).await;
    // The view shows grants only (no revision, switch or matrix), and the master switch being off changes nothing.
    let view = json::to_value(&h.service.settings_view());
    assert_eq!(view.as_object().unwrap().keys().collect::<Vec<_>>(), ["grants"]);
    assert_eq!(h.found(query("desktops")).as_deref(), Some("g-old"));
    assert_eq!(h.found(query("future-family")), None);
    let added = h.add(grant("desktops", GrantScope::Chat, "t3"));
    assert_eq!(h.published.borrow().last(), Some(&AgentToolsChangedPayload { thread_id: Some("t3".into()) }));
    let disk = h.disk().await;
    for key in ["revision", "enabled", "futureTopLevel", "toolsets", "toolsetDeclines"] {
        assert_eq!(disk[key], raw[key], "{key}");
    }
    let ids: Vec<_> = disk["grants"].as_array().unwrap().iter().map(|grant| grant["id"].clone()).collect();
    assert_eq!(ids, [json!("g-old"), json!("g-new"), json!(added), json!(42)]);
    // A grant's unknown field is kept (its use above stamped `lastUsedAt`).
    let mut used = raw["grants"][0].clone();
    used["lastUsedAt"] = json!(date::iso(now()));
    assert_eq!(disk["grants"][0], used);
}

/// a corrupt file is moved aside: defaults apply and no grant is honoured (fail closed)
#[rt::test]
async fn a_corrupt_file_is_moved_aside() {
    let moved = |files: Vec<String>| files.iter().any(|file| file.starts_with("agent-tools.json.corrupt-"));
    let h = harness(Some(r#"{"version": 1, "grants": {"id":"g1"} }"#)).await;
    assert!(moved(h.files().await));
    assert_eq!(h.found(query("desktops")), None);
    assert!(!h.warnings.0.borrow().is_empty());
    // The store works from the defaults on.
    h.add(grant("desktops", GrantScope::Chat, "t1"));
    assert_eq!(h.disk().await["grants"].as_array().unwrap().len(), 1);
    // Bad JSON and another version too.
    assert!(moved(harness(Some("{nope")).await.files().await));
    assert!(moved(harness(Some(r#"{"version": 2}"#)).await.files().await));
}

/// an unreadable file makes the store read-only: no grants, every mutation 503, nothing written over it
#[rt::test]
async fn an_unreadable_file_makes_the_store_read_only() {
    if rt::process::getuid() == 0 {
        return; // root reads every file
    }
    let contents = json!({ "version": 1, "grants": [{ "id": "g1", "family": "desktops", "scope": "project", "projectPath": "/w/ws/p", "createdAt": "x" }] });
    let h = harness(Some(&json::stringify(&contents))).await;
    fs::chmod(&h.file, 0o000).await.unwrap();
    let service = AgentToolsService::new(AgentToolsServiceOptions { file: h.file.clone(), ..Default::default() });
    service.load().await;
    assert!(service.is_read_only());
    assert_eq!(service.find_grant(&query("desktops")), None);
    assert_eq!(refusal(service.add_grant(&grant("desktops", GrantScope::Chat, "t1"), None).unwrap_err()).status, 503);
    fs::chmod(&h.file, 0o600).await.unwrap();
    assert_eq!(h.disk().await, contents, "untouched");
}

/// grants: full-access only; lastUsedAt stamped; revocation effective for the next call; workflows ids appended
#[rt::test]
async fn grants() {
    let h = harness(None).await;
    let desk = h.add(grant("desktops", GrantScope::Chat, "t1"));
    assert_eq!(h.add(grant("desktops", GrantScope::Chat, "t1")), desk, "no duplicate");
    assert_eq!(h.found(AgentToolGrantQuery { caller_runtime_mode: "auto".into(), ..query("desktops") }), None, "below full access: never");
    assert_eq!(h.found(AgentToolGrantQuery { workflow_owned: true, ..query("desktops") }), None, "workflow-owned: never");
    assert_eq!(h.found(AgentToolGrantQuery { thread_id: "t2".into(), ..query("desktops") }), None, "another chat: never");
    h.advance(1000);
    let used_at = date::iso(now() + 1000);
    assert_eq!(h.service.find_grant(&query("desktops")).unwrap().last_used_at.as_ref(), Some(&used_at));
    assert_eq!(h.disk().await["grants"][0]["lastUsedAt"], json!(used_at));
    h.service.revoke_grant(&desk).unwrap();
    assert_eq!(h.found(query("desktops")), None, "revoked: the next call cards again");
    let gone = refusal(h.service.revoke_grant(&desk).unwrap_err());
    assert_eq!((gone.status, gone.code.as_str()), (404, "GRANT_NOT_FOUND"));

    let wf = h.add(NewAgentToolGrant { workflow_id: Some("wf1".into()), ..grant("workflows", GrantScope::Chat, "t1") });
    let record = |thread_id: &str, workflow_id: &str, grant_id: &str| {
        h.service
            .record_workflow_in_grant(&WorkflowInGrant {
                thread_id: thread_id.into(),
                caller_project_path: "/w/ws/p".into(),
                workflow_id: workflow_id.into(),
                grant_id: grant_id.into(),
            })
            .unwrap()
    };
    assert_eq!(h.found(run_of("wf1")).as_ref(), Some(&wf));
    assert_eq!(h.found(run_of("wf2")), None, "not approved in this chat");
    assert_eq!(h.found(query("workflows")), None, "a create is never covered");
    assert_eq!(record("t1", "wf2", &wf).as_ref(), Some(&wf));
    assert_eq!(h.found(run_of("wf2")).as_ref(), Some(&wf));
    assert_eq!(record("t9", "wf3", &wf), None, "another chat's");
    assert_eq!(record("t1", "wf3", "g-unknown"), None, "no fallback");
    let union = AgentToolGrantQuery { projects: vec!["/w/ws/p".into(), "/w/ws/other".into()], ..run_of("wf1") };
    assert_eq!(h.found(union), None, "a project union beyond the caller's");

    let target = h.add(NewAgentToolGrant { target_project_path: Some("/w/other/q".into()), ..grant("cross-project", GrantScope::Chat, "t1") });
    let reaching = |path: &str| AgentToolGrantQuery { target_project_path: Some(path.into()), ..query("cross-project") };
    assert_eq!(h.found(reaching("/w/other/q")), Some(target));
    assert_eq!(h.found(reaching("/w/other/r")), None);
    h.add(grant("desktops", GrantScope::Project, "t1"));
    assert_eq!(h.service.revoke_grants(Some("t1")).unwrap(), 2, "one chat's grants (its chat grants only)");
    assert_eq!(h.service.settings_view().grants.len(), 1);
    assert_eq!(h.service.revoke_grants(None).unwrap(), 1, "Revoke all");
}

/// a closed chat's chat grants and legacy rows are deleted; project grants and other chats' rows stay
#[rt::test]
async fn a_closed_chats_rows_are_deleted() {
    let contents = json!({
        "version": 1,
        "toolsets": { "threads": { "t1": { "notes": true }, "t2": { "notes": false } } },
        "toolsetDeclines": { "t1": { "desktops": "2026-10-15T09:50:00.000Z" } },
        "grants": []
    });
    let h = harness(Some(&json::stringify(&contents))).await;
    h.add(grant("desktops", GrantScope::Chat, "t1"));
    let project = h.add(grant("desktops", GrantScope::Project, "t1"));
    h.service.remove_thread("t1");
    let disk = h.disk().await;
    assert_eq!(disk["toolsets"]["threads"], json!({ "t2": { "notes": false } }));
    assert_eq!(disk["toolsetDeclines"], json!({}));
    let ids: Vec<_> = disk["grants"].as_array().unwrap().iter().map(|grant| grant["id"].as_str().unwrap()).collect();
    assert_eq!(ids, [project]);
    // Nothing of the chat left: no write, no event.
    let published = h.published.borrow().len();
    h.service.remove_thread("t1");
    assert_eq!(h.published.borrow().len(), published);
}

/// a missing project's grants are pruned only after repeated misses over time, never by a read
#[rt::test]
async fn a_missing_projects_grants() {
    let exists = Rc::new(Cell::new(false));
    let answer = exists.clone();
    let h = harness_with(None, Some(Rc::new(move |_| answer.get()))).await;
    let id = h.add(grant("desktops", GrantScope::Project, "t1"));
    let listed = || h.service.settings_view().grants.len();
    let before = json::stringify(&h.disk().await);
    for _ in 0..5 {
        assert_eq!(listed(), 1, "GET never prunes");
    }
    assert_eq!(json::stringify(&h.disk().await), before, "GET never writes");
    // Misses within the hour: kept, however many.
    for _ in 0..5 {
        h.found(query("desktops"));
    }
    assert_eq!(listed(), 1);
    // The project comes back: the count resets.
    exists.set(true);
    assert_eq!(h.found(query("desktops")), Some(id));
    exists.set(false);
    h.advance(2 * 60 * 60 * 1000);
    h.found(query("desktops"));
    h.found(query("desktops"));
    assert_eq!(listed(), 1, "two misses since the reset");
    h.advance(60 * 60 * 1000);
    h.found(query("desktops"));
    assert_eq!(listed(), 0, "three misses over an hour: pruned");
    assert_eq!(h.disk().await["grants"], json!([]));
}

/// writes are serialized: the last write carries the last state
#[rt::test]
async fn writes_are_serialized() {
    let h = harness(None).await;
    for i in 0..20 {
        h.add(grant("desktops", GrantScope::Chat, &format!("t{i}")));
    }
    assert_eq!(h.disk().await["grants"].as_array().unwrap().len(), 20);
}

/// The log says what became of a file the store cannot use, in the words of `service.ts`.
#[rt::test]
async fn an_unusable_file_is_logged() {
    let dir = temp_dir("orq-agent-tools-log-");
    let file = dir.join("agent-tools.json");
    let lines = Rc::new(Warnings::default());
    let at = |file: String| {
        AgentToolsService::new(AgentToolsServiceOptions { file, now: Some(Rc::new(now)), logger: Some(lines.clone()), ..Default::default() })
    };
    fs::mkdir(&file, fs::MkdirOptions::default()).await.unwrap();
    at(file.clone()).load().await;
    fs::rmdir(&file).await.unwrap();
    for text in ["{ not json", "[]", r#"{"version":2}"#, r#"{"version":1,"grants":["x"]}"#] {
        fs::write_file(&file, text).await.unwrap();
        at(file.clone()).load().await;
    }
    // A regular file where the file's directory should be: the write fails, the grant stands for this run.
    let blocked = at(format!("{file}/agent-tools.json"));
    blocked.add_grant(&grant("desktops", GrantScope::Chat, "t1"), None).unwrap();
    blocked.flush().await;
    let corrupt = |detail: &str| {
        format!("agent-tools.json is corrupt ({detail}); moved it to {file}.corrupt-2026-10-15T10-00-00-000Z. Defaults apply and no grant is honoured.")
    };
    let expected = [
        "agent-tools.json could not be read (EISDIR). Agent tool settings are read-only and no grant is honoured until it is fixed and the daemon restarts.".to_owned(),
        corrupt("Expected property name or '}' in JSON at position 2 (line 1 column 3)"),
        corrupt("Not an agent-tools file (not an object)"),
        corrupt("Not a version-1 agent-tools file (version 2)"),
        "agent-tools.json: 1 grant(s) this build cannot read are never honoured; they stay in the file.".to_owned(),
        "Failed to persist agent-tools.json Error".to_owned(),
    ];
    assert_eq!(*lines.0.borrow(), expected);
}
