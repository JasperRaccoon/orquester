//! The cases of apps/daemon/src/workflows/reference-index.test.ts above the index alone (those are beside the index, in `orq-workflows-1`):
//! how the definitions store keeps it (one synchronous step with every write; rebuilt by `load`), how it fails closed, the `expectCallers`
//! precondition that closes the race between a card and its write, and the read-only routes.
use super::routes::{ProjectPathTarget, WorkflowRouteDeps, register_workflow_routes};
use super::run_store::{FileRunStore, RunStoreOptions};
use super::secrets::{WorkflowSecretsService, WorkflowSecretsServiceOptions};
use super::service::{WorkflowService, WorkflowServiceOptions};
use super::test_support::{Lines, rejects};
use fastify::{Fastify, FastifyOptions, Inject};
use orq_api_5::api_pkg::{WorkflowWriteResponse, workflow_routes};
use orq_workflows_1::workflows::reference_index::{CallersAnswer, PromptUsesAnswer};
use rt::console::Logger;
use rt::json::{self, Value};
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

fn sub(id: &str, target: &str) -> Value {
    json!({ "id": id, "name": format!("Run {id}"), "type": "workflow", "position": { "x": 0, "y": 0 }, "config": { "workflowId": target } })
}
fn stored(id: &str, nodes: Vec<Value>) -> Value {
    let mut all = vec![json!({ "id": "t", "name": "Start", "type": "trigger.manual", "position": { "x": 0, "y": 0 }, "config": {} })];
    all.extend(nodes);
    let stamp = "2026-10-16T10:00:00.000Z";
    json!({
        "id": id, "name": id.to_uppercase(), "enabled": false, "revision": 0,
        "project": { "kind": "existing", "projectPath": format!("/w/acme/{id}") },
        "settings": {
            "overlap": "skip", "maxConcurrent": 2, "timezone": "UTC", "notify": { "onFailure": true, "onSuccess": false }, "keepFailedTempDays": 3
        },
        "nodes": all, "edges": [], "createdAt": stamp, "updatedAt": stamp
    })
}
fn ids(answer: &CallersAnswer) -> Option<Vec<String>> {
    answer.callers.as_ref().map(|callers| callers.iter().map(|caller| caller.workflow_id.clone()).collect())
}
fn used_by(answer: &PromptUsesAnswer) -> Vec<String> {
    answer.workflows.iter().map(|entry| entry.reference.workflow_id.clone()).collect()
}
fn says(reason: &Option<String>, text: &str) -> bool {
    reason.as_deref().is_some_and(|reason| reason.contains(text))
}

fn create_request(name: &str, nodes: Vec<Value>) -> Value {
    let mut all = vec![json!({ "id": "t", "type": "trigger.manual", "name": "Start" })];
    all.extend(nodes);
    json!({ "name": name, "project": { "kind": "existing", "projectPath": "/w/acme/app" }, "settings": { "timezone": "UTC" }, "nodes": all })
}
fn call(id: &str, name: &str, target: &str) -> Value {
    json!({ "id": id, "type": "workflow", "name": name, "config": { "workflowId": target } })
}
fn patch(revision: i64, op: Value) -> Value {
    json!({ "revision": revision, "ops": [op] })
}
fn new_service(file: &str, logger: Rc<dyn Logger>) -> Rc<WorkflowService> {
    WorkflowService::new(WorkflowServiceOptions {
        file: file.into(),
        logger: Some(logger),
        secret_names: None,
        saved_prompt_ids: None,
        session_profile_ids: None,
        agent_catalog: None,
    })
}
async fn service(file: &str) -> Rc<WorkflowService> {
    let store = new_service(file, Lines::new());
    store.load().await.unwrap();
    store
}
async fn create(store: &WorkflowService, request: Value) -> String {
    store.create(&request).await.unwrap().workflow.id
}

/// the store keeps the index through create, patch, replace, duplicate and delete; a reload rebuilds the same answers from disk
#[rt::test]
async fn store_keeps_the_index_through_every_write() {
    let dir = temp_dir("orq-wf-refs-");
    let file = dir.join("workflows.json");
    let store = service(&file).await;
    let refs = &store.references;
    let child = create(&store, create_request("Child", vec![])).await;
    let parent = create(&store, create_request("Parent", vec![call("s", "Call", &child)])).await;
    assert_eq!(ids(&refs.callers(&child)), Some(vec![parent.clone()]));
    // Patched: the block re-targeted to nothing it knows, then back.
    let other = create(&store, create_request("Other", vec![])).await;
    let retarget = json!({ "op": "update_node", "node": "Call", "set": { "config": { "workflowId": other } } });
    store.patch(&parent, &patch(0, retarget)).await.unwrap();
    assert_eq!(ids(&refs.callers(&child)), Some(vec![]));
    assert_eq!(ids(&refs.callers(&other)), Some(vec![parent.clone()]));
    // Renamed block: still the same reference.
    store.patch(&parent, &patch(1, json!({ "op": "rename_node", "node": "Call", "to": "RunOther" }))).await.unwrap();
    assert_eq!(ids(&refs.callers(&other)), Some(vec![parent.clone()]));
    // Replaced whole: uses a saved prompt instead.
    let current = store.require(&parent).unwrap();
    let mut body = json::to_value(&*current);
    for key in ["id", "revision", "createdAt", "updatedAt"] {
        json::delete(body.as_object_mut().unwrap(), key);
    }
    let ask = json!({
        "id": "a", "name": "Ask", "type": "agent", "position": { "x": 0, "y": 0 },
        "config": { "prompt": { "kind": "saved", "promptId": "p1" }, "chain": [{ "agent": "claude", "model": "opus" }] }
    });
    body["nodes"] = json!([body["nodes"][0], ask]);
    store.replace(&parent, &json!({ "revision": current.revision, "workflow": body })).await.unwrap();
    assert_eq!(ids(&refs.callers(&other)), Some(vec![]));
    assert_eq!(used_by(&refs.prompt_uses("p1")), [parent.clone()]);
    let revision = store.require(&parent).unwrap().revision;
    store.patch(&parent, &patch(revision, json!({ "op": "rename_node", "node": "Ask", "to": "AskRenamed" }))).await.unwrap();
    let nodes = json::to_value(&refs.prompt_uses("p1").workflows[0].nodes);
    assert_eq!(nodes, json!([{ "id": "a", "name": "AskRenamed" }]), "the prompt use keeps its current block name");
    // Duplicated: the copy uses it too.
    let copy = store.duplicate(&parent).await.unwrap().workflow.id;
    assert_eq!(used_by(&refs.prompt_uses("p1")), [parent.clone(), copy.clone()]);
    // Deleted.
    store.delete(&copy, None, None).await.unwrap();
    assert_eq!(used_by(&refs.prompt_uses("p1")), [parent.clone()]);
    store.patch(&other, &patch(0, json!({ "op": "add_node", "node": call("s2", "CallChild", &child) }))).await.unwrap();
    store.flush().await;
    let answers = |store: &WorkflowService| (ids(&store.references.callers(&child)), used_by(&store.references.prompt_uses("p1")));
    let before = answers(&store);
    // Startup: rebuilt from disk, the same answers.
    assert_eq!(answers(&*service(&file).await), before);
    assert_eq!(before.0, Some(vec![other]));
}

/// startup tolerates other builds' records: an unreadable one that names a workflow makes its callers unknown; an unreadable file makes
/// every answer unknown
#[rt::test]
async fn startup_tolerates_other_builds_records() {
    let dir = temp_dir("orq-wf-refs-");
    let mut parent = stored("parent", vec![sub("s", "child")]);
    parent["futureField"] = json!({ "kept": true });
    let newer = json!({
        "id": "newer", "name": "From a newer build",
        "nodes": [{ "id": "n", "type": "workflow.remote", "config": { "workflowId": "lone", "promptId": "p1" } }]
    });
    let content = json!({ "version": 1, "workflows": [stored("child", vec![]), parent, stored("lone", vec![]), newer] });
    let store = service(&dir.write("workflows.json", content.to_string())).await;
    assert_eq!(store.list().iter().map(|workflow| workflow.id.clone()).collect::<Vec<_>>(), ["child", "parent", "lone"]);
    let callers = ids(&store.references.callers("child"));
    assert_eq!(callers, Some(vec!["parent".into()]), "an unknown field on a readable record is tolerated");
    let lone = store.references.callers("lone");
    assert_eq!(lone.callers, None, "named by the record this build cannot read: unknown, never none");
    assert!(store.references.prompt_uses("p1").unknown_reason.is_some());
    // Fail closed in the precondition too: the write is refused rather than judged on a guess.
    rejects(store.delete("lone", None, Some(&[])).await, 409, "CALLERS_CHANGED");
    assert!(store.get("lone").is_some());

    // A file that cannot be read at all (a directory where it should be).
    let dir = temp_dir("orq-wf-refs-");
    dir.write("workflows.json/keep", "");
    let blocked = service(&dir.join("workflows.json")).await;
    assert!(blocked.blocked().is_some());
    assert_eq!(blocked.references.callers("anything").callers, None);
    assert!(says(&blocked.references.prompt_uses("p1").unknown_reason, "could not be read"));
}

/// race: an answer never lags a save that landed, and a write whose callers changed since the card is refused (CALLERS_CHANGED), nothing saved
#[rt::test]
async fn changed_callers_refuse_the_write() {
    let dir = temp_dir("orq-wf-refs-");
    let store = service(&dir.join("workflows.json")).await;
    let target = create(&store, create_request("Target", vec![])).await;
    // What a card (or a grant's check) saw: no callers.
    let seen = store.references.callers(&target);
    assert_eq!(ids(&seen), Some(vec![]));
    // A create that runs it is in flight (not awaited): the index already answers with it, for the map and the index change in the same
    // synchronous step, before the file write.
    let (creating, request) = (store.clone(), create_request("Caller", vec![call("s", "Call", &target)]));
    let in_flight: rt::Promise<rt::Result<WorkflowWriteResponse>> = rt::spawn(async move { creating.create(&request).await });
    let during = store.references.callers(&target);
    assert!(!in_flight.is_settled());
    assert_eq!(during.callers.map(|callers| callers.len()), Some(1), "never a stale \"no callers\" while the save is in flight");
    assert!(during.version > seen.version);
    let caller = in_flight.await.unwrap().workflow.id;
    // The write approved on the old answer is refused in the same step it would apply: nothing saved.
    let rename = |revision: i64, name: &str, expected: Value| {
        json!({ "revision": revision, "ops": [{ "op": "set_name", "name": name }], "expectCallers": expected })
    };
    rejects(store.patch(&target, &rename(0, "Changed", json!([]))).await, 409, "CALLERS_CHANGED");
    let kept = store.require(&target).unwrap();
    assert_eq!((kept.name.as_str(), kept.revision), ("Target", 0));
    rejects(store.delete(&target, None, Some(&[])).await, 409, "CALLERS_CHANGED");
    assert!(store.get(&target).is_some());
    // With the callers as they are now: applied.
    store.patch(&target, &rename(0, "Changed", json!([caller]))).await.unwrap();
    assert_eq!(store.require(&target).unwrap().name, "Changed");
    // A deleted caller: the old expectation is stale again.
    store.delete(&caller, None, None).await.unwrap();
    rejects(store.patch(&target, &rename(1, "Again", json!([caller]))).await, 409, "CALLERS_CHANGED");
    rejects(store.patch(&target, &rename(1, "Again", json!("x"))).await, 400, "INVALID_REQUEST");
    store.delete(&target, Some(1), Some(&[])).await.unwrap();
    assert!(store.get(&target).is_none());
}

struct App {
    app: Fastify,
    store: Rc<WorkflowService>,
    _dir: TempDir,
}
impl App {
    async fn new(project_path_filter: Option<Rc<dyn Fn(&str) -> Option<ProjectPathTarget>>>) -> Self {
        let dir = temp_dir("orq-wf-refs-");
        let options = WorkflowSecretsServiceOptions { file: dir.join("workflow-secrets.json"), logger: Some(Lines::new()) };
        let secrets = WorkflowSecretsService::new(options);
        secrets.load().await;
        let store = service(&dir.join("workflows.json")).await;
        let run_store = FileRunStore::new(RunStoreOptions { dir: dir.join("workflow-runs"), logger: Some(Lines::new()) });
        run_store.init().await;
        let app = Fastify::new(FastifyOptions::default());
        let deps = WorkflowRouteDeps {
            service: store.clone(),
            secrets,
            run_store,
            engine: Rc::new(|| None),
            saved_prompt_ids: Rc::new(|| vec!["p1".into()]),
            project_path_filter,
            projects: None,
            agent_catalog_ready: None,
        };
        register_workflow_routes(&app, deps);
        app.ready().await.unwrap();
        Self { app, store, _dir: dir }
    }
    async fn get(&self, url: String) -> Value {
        self.app.inject(Inject::get(url)).await.unwrap().json().unwrap()
    }
}

/// `[workflowId, workspace, nodes]` of each use.
fn uses(answer: &Value) -> Vec<Value> {
    answer["workflows"].as_array().unwrap().iter().map(|entry| json!([entry["workflowId"], entry["workspace"], entry["nodes"]])).collect()
}

/// routes: GET the references of a workflow, a saved prompt and an Agent Profile; DELETE ?expectCallers= is the same precondition
#[rt::test]
async fn reference_routes_and_the_delete_precondition() {
    let workspace = |path: &str| path.split('/').nth(2).unwrap_or_default().to_owned();
    let filter = move |path: &str| path.starts_with("/w/").then(|| ProjectPathTarget { path: path.into(), workspace: workspace(path) });
    let app = App::new(Some(Rc::new(filter))).await;
    let child = create(&app.store, create_request("Child", vec![])).await;
    let ask = json!({
        "id": "a", "type": "agent", "name": "Ask", "config": { "prompt": { "kind": "saved", "promptId": "p1" }, "profileId": "prof-1" }
    });
    let mut request = create_request("Parent", vec![call("s", "Call", &child), ask]);
    let project = json!({ "kind": "temp", "workspace": "beta", "source": { "kind": "empty" } });
    request["project"] = project.clone();
    let parent = create(&app.store, request).await;

    let mut refs = app.get(workflow_routes::workflow_references(&child)).await;
    assert!(refs["version"].as_i64().unwrap() > 0);
    refs["version"] = 0.into();
    let caller = json!({ "workflowId": parent, "name": "Parent", "enabled": false, "revision": 0, "project": project, "workspace": "beta" });
    assert_eq!(refs, json!({ "version": 0, "workflowId": child, "calls": [], "callers": [caller] }));
    let parent_refs = app.get(workflow_routes::workflow_references(&parent)).await;
    assert_eq!((&parent_refs["calls"], &parent_refs["callers"]), (&json!([child]), &json!([])));
    let of_parent = [json!([parent, "beta", [{ "id": "a", "name": "Ask" }]])];
    let prompt_uses = app.get(workflow_routes::prompt_references("p1")).await;
    assert_eq!(uses(&prompt_uses), of_parent);
    assert!(prompt_uses.get("unknownReason").is_none());
    assert!(uses(&app.get(workflow_routes::prompt_references("p9")).await).is_empty());
    let profile_uses = app.get(workflow_routes::profile_references("prof-1")).await;
    assert_eq!(profile_uses["profileId"], "prof-1");
    assert_eq!(uses(&profile_uses), of_parent);
    assert!(uses(&app.get(workflow_routes::profile_references("prof-9")).await).is_empty());

    let delete = |expected: &str| app.app.inject(Inject::delete(format!("{}?expectCallers={expected}", workflow_routes::workflow(&child))));
    let stale = delete("").await.unwrap();
    assert_eq!(stale.status_code, 409);
    assert_eq!(stale.json().unwrap()["error"]["code"], "CALLERS_CHANGED");
    assert!(app.store.get(&child).is_some());
    let body = json!({ "revision": 0, "ops": [{ "op": "set_name", "name": "C2" }], "expectCallers": [] });
    let patched = app.app.inject(Inject::post(workflow_routes::patch(&child)).json(&body)).await.unwrap();
    assert_eq!(patched.status_code, 409);
    assert_eq!(delete(&parent).await.unwrap().status_code, 204);
    assert!(app.store.get(&child).is_none());
    app.app.close().await.unwrap();
}

/// What the index answers for `child` and `p1` each time the store warns.
#[derive(Default)]
struct Watcher {
    store: RefCell<Weak<WorkflowService>>,
    warned: Cell<usize>,
}
impl Logger for Watcher {
    fn warn(&self, _line: &str) {
        let store = self.store.borrow().upgrade().unwrap();
        assert_eq!(store.list().len(), 2, "the map is filled before the warning");
        let answer = store.references.callers("child");
        assert_eq!(answer.callers, None, "never the partial map as known");
        assert!(answer.unknown_reason.is_some());
        assert!(store.references.prompt_uses("p1").unknown_reason.is_some());
        self.warned.set(self.warned.get() + 1);
    }
}

/// a load that fails part-way never leaves a known index: every answer is unknown, and the error is rethrown (a Rust logger cannot fail a
/// load: see NOT_PORTED.md. What it would leave is checked from inside it.)
#[rt::test]
async fn part_way_load_never_shows_a_known_index() {
    let dir = temp_dir("orq-wf-refs-");
    // A readable child and caller, and a record this build cannot read: the map is filled before the warning.
    let content = json!({ "version": 1, "workflows": [stored("child", vec![]), stored("parent", vec![sub("s", "child")]), { "id": "newer" }] });
    let watcher = Rc::new(Watcher::default());
    let store = new_service(&dir.write("workflows.json", content.to_string()), watcher.clone());
    *watcher.store.borrow_mut() = Rc::downgrade(&store);
    // Dropped part-way (the only way a load ends early here): unknown.
    assert!(futures::FutureExt::now_or_never(store.load()).is_none());
    assert_eq!(store.references.callers("child").callers, None);
    store.load().await.unwrap();
    assert_eq!(watcher.warned.get(), 1);
    assert_eq!(ids(&store.references.callers("child")), Some(vec!["parent".into()]));
}

/// routes without a wired projectPathFilter name no guessed workspace for an existing project (a temp project's stays)
#[rt::test]
async fn reference_routes_name_no_guessed_workspace() {
    let app = App::new(None).await;
    let child = create(&app.store, create_request("Child", vec![])).await;
    let existing = create(&app.store, create_request("Existing", vec![call("s", "Call", &child)])).await;
    let mut request = create_request("Temp", vec![call("s", "Call", &child)]);
    request["project"] = json!({ "kind": "temp", "workspace": "beta", "source": { "kind": "empty" } });
    let temp = create(&app.store, request).await;
    let refs = app.get(workflow_routes::workflow_references(&child)).await;
    let callers: Vec<Value> = refs["callers"].as_array().unwrap().iter().map(|c| json!([c["workflowId"], c.get("workspace")])).collect();
    assert_eq!(callers, [json!([existing, null]), json!([temp, "beta"])]);
    app.app.close().await.unwrap();
}
