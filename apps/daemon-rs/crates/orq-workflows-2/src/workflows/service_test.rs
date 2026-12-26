use super::super::summary::{RunSummaries, WorkflowSummaryDeps, build_workflow_summary};
use super::super::test_support::{Lines, names_in, rejects};
use super::*;
use orq_api_5::api_pkg::WorkflowRunSummary;
use rt::fs::sync;
use rt::testing::temp_dir;
use serde_json::json;

fn make_service(file: &str) -> (Rc<WorkflowService>, Rc<Lines>) {
    let lines = Lines::new();
    let options = WorkflowServiceOptions {
        file: file.into(),
        logger: Some(lines.clone()),
        secret_names: None,
        saved_prompt_ids: None,
        session_profile_ids: None,
        agent_catalog: None,
    };
    (WorkflowService::new(options), lines)
}
async fn loaded(file: &str) -> Rc<WorkflowService> {
    let (service, _) = make_service(file);
    service.load().await.unwrap();
    service
}

fn with(mut base: Value, over: Value) -> Value {
    json::spread(base.as_object_mut().unwrap(), &over);
    base
}
fn request(over: Value) -> Value {
    let base = json!({
        "name": "Nightly",
        "project": { "kind": "existing", "projectPath": "/w/ws/app" },
        "settings": { "timezone": "UTC" },
        "nodes": [{ "id": "t", "type": "trigger.manual", "name": "Start" }, { "id": "c", "type": "code", "name": "Run" }],
        "edges": [{ "source": "t", "target": "c" }]
    });
    with(base, over)
}
/// A request whose sub-workflow block has no target: a validation ERROR, but schema-valid.
fn request_with_errors(over: Value) -> Value {
    let base = request(json!({
        "nodes": [{ "id": "t", "type": "trigger.manual", "name": "Start" }, { "id": "s", "type": "workflow", "name": "Child" }],
        "edges": [{ "source": "t", "target": "s" }]
    }));
    with(base, over)
}
fn set_name(revision: i64, name: &str) -> Value {
    json!({ "revision": revision, "ops": [{ "op": "set_name", "name": name }] })
}
fn has_error(problems: &[WorkflowProblem], code: &str) -> bool {
    let problems = json::to_value(problems);
    problems.as_array().unwrap().iter().any(|problem| problem["severity"] == "error" && problem["code"] == code)
}
fn read(file: &str) -> Value {
    json::parse(&sync::read_file_to_string(file).unwrap()).unwrap()
}

/// create → read back; persisted atomically at 0600; a reload lists it
#[rt::test]
async fn create_persists_and_reloads() {
    let dir = temp_dir("orq-wf-service-");
    let file = dir.join("daemon/workflows.json");
    let service = loaded(&file).await;
    let created = service.create(&request(json!({}))).await.unwrap();
    assert_eq!((created.workflow.name.as_str(), created.workflow.revision, created.workflow.enabled), ("Nightly", 0, false));
    let problems = json::to_value(&created.problems);
    assert!(!problems.as_array().unwrap().iter().any(|problem| problem["severity"] == "error"), "{problems}");
    assert_eq!(sync::stat(&file).unwrap().mode & 0o777, 0o600);
    assert!(!names_in(&dir.join("daemon")).iter().any(|name| name.ends_with(".tmp")));

    let again = loaded(&file).await;
    assert_eq!(again.list().iter().map(|w| &w.id).collect::<Vec<_>>(), [&created.workflow.id]);
    assert_eq!(*again.get(&created.workflow.id).unwrap(), created.workflow);
}

/// tolerant load: rejected entries and unknown keys are written back verbatim and never listed
#[rt::test]
async fn rejected_entries_and_unknown_keys_are_kept() {
    let dir = temp_dir("orq-wf-service-");
    let file = dir.join("workflows.json");
    let good = loaded(&file).await.create(&request(json!({}))).await.unwrap().workflow;
    let newer_shape = json!({ "id": "future", "name": "From a newer build", "project": { "kind": "cloud" }, "createdAt": "x" });
    let mut workflows = read(&file)["workflows"].as_array().unwrap().clone();
    workflows.extend([newer_shape.clone(), json::to_value(&good)]);
    dir.write("workflows.json", json!({ "version": 1, "workflows": workflows, "futureKey": { "keep": true } }).to_string());

    let service = loaded(&file).await;
    let listed = service.list().iter().map(|w| w.id.clone()).collect::<Vec<_>>();
    assert_eq!(listed, [good.id.clone()], "the malformed entry and the repeated id are not listed");

    service.patch(&good.id, &set_name(good.revision, "Renamed")).await.unwrap();
    let written = read(&file);
    assert_eq!(written["futureKey"], json!({ "keep": true }));
    assert_eq!(written["workflows"][1], newer_shape);
    assert_eq!(written["workflows"][2]["id"], good.id, "the repeated id rides along verbatim");
    assert_eq!(written["workflows"][0]["name"], "Renamed");
}

/// a corrupt or foreign-version file is moved aside, never overwritten
#[rt::test]
async fn corrupt_or_foreign_file_is_moved_aside() {
    for content in ["{not json".to_owned(), json!({ "version": 2, "workflows": [] }).to_string()] {
        let dir = temp_dir("orq-wf-service-");
        let (service, lines) = make_service(&dir.write("workflows.json", &content));
        service.load().await.unwrap();
        assert!(service.list().is_empty());
        let names = names_in(&dir);
        let aside = names.iter().find(|name| name.starts_with("workflows.json.corrupt-")).unwrap_or_else(|| panic!("moved aside: {names:?}"));
        assert_eq!(sync::read_file_to_string(&dir.join(aside)).unwrap(), content);
        assert!(lines.all().iter().any(|line| line.starts_with("warn:")));
        // Writable afterwards: a fresh file.
        service.create(&request(json!({}))).await.unwrap();
        assert_eq!(service.list().len(), 1);
    }
}

/// an unreadable path blocks mutation with 503 WORKFLOWS_UNAVAILABLE and preserves content
#[rt::test]
async fn unreadable_path_blocks_mutation() {
    let dir = temp_dir("orq-wf-service-");
    let sentinel = dir.write("workflows.json/keep", "original");
    let service = loaded(&dir.join("workflows.json")).await;
    rejects(service.create(&request(json!({}))).await, 503, "WORKFLOWS_UNAVAILABLE");
    assert_eq!(sync::read_file_to_string(&sentinel).unwrap(), "original");
}

/// revisions: +1 on every write, a stale revision is a 409 naming the current one
#[rt::test]
async fn revisions_count_and_conflict() {
    let dir = temp_dir("orq-wf-service-");
    let service = loaded(&dir.join("workflows.json")).await;
    let created = service.create(&request(json!({}))).await.unwrap().workflow;

    let patched = service.patch(&created.id, &set_name(0, "Second")).await.unwrap().workflow;
    assert_eq!(patched.revision, 1);
    let mut body = json::to_value(&patched);
    for key in ["id", "revision", "createdAt", "updatedAt"] {
        json::delete(body.as_object_mut().unwrap(), key);
    }
    let third = json!({ "revision": 1, "workflow": with(body.clone(), json!({ "name": "Third" })) });
    let replaced = service.replace(&created.id, &third).await.unwrap().workflow;
    assert_eq!((replaced.revision, replaced.name.as_str()), (2, "Third"));
    assert_eq!(replaced.created_at, created.created_at);

    rejects(service.patch(&created.id, &json!({ "revision": 1, "ops": [] })).await, 409, "REVISION_CONFLICT");
    rejects(service.replace(&created.id, &json!({ "revision": 0, "workflow": body })).await, 409, "REVISION_CONFLICT");
    rejects(service.delete(&created.id, Some(1), None).await, 409, "REVISION_CONFLICT");
    assert_eq!(*service.get(&created.id).unwrap(), replaced);
    rejects(service.patch("nope", &json!({ "revision": 0, "ops": [] })).await, 404, "WORKFLOW_NOT_FOUND");
}

/// a bad patch op is 400 INVALID_WORKFLOW naming the op, and changes nothing
#[rt::test]
async fn bad_patch_op_changes_nothing() {
    let dir = temp_dir("orq-wf-service-");
    let service = loaded(&dir.join("workflows.json")).await;
    let created = service.create(&request(json!({}))).await.unwrap().workflow;
    let ops = json!([{ "op": "set_name", "name": "Changed" }, { "op": "remove_node", "node": "NoSuchBlock" }]);
    let error = rejects(service.patch(&created.id, &json!({ "revision": 0, "ops": ops })).await, 400, "INVALID_WORKFLOW");
    assert_eq!(error.body().error.op_index, Some(1), "the body names the op (the MCP's update_workflow reads it)");
    let kept = service.get(&created.id).unwrap();
    assert_eq!((kept.name.as_str(), kept.revision), ("Nightly", 0));
}

/// a definition with errors saves disabled, but can never be (or stay) enabled
#[rt::test]
async fn definition_with_errors_is_never_enabled() {
    let dir = temp_dir("orq-wf-service-");
    let service = loaded(&dir.join("workflows.json")).await;
    let saved = service.create(&request_with_errors(json!({}))).await.unwrap();
    assert!(has_error(&saved.problems, "subworkflow_unset"));
    assert!(!saved.workflow.enabled);

    let enable = json!({ "revision": 0, "ops": [{ "op": "set_enabled", "enabled": true }] });
    let refusal = rejects(service.patch(&saved.workflow.id, &enable).await, 400, "INVALID_WORKFLOW");
    assert!(has_error(&refusal.problems.unwrap(), "subworkflow_unset"));
    assert!(!service.get(&saved.workflow.id).unwrap().enabled);
    rejects(service.create(&request_with_errors(json!({ "enabled": true }))).await, 400, "INVALID_WORKFLOW");

    // An enabled, valid workflow refuses an edit that introduces an error.
    let valid = service.create(&request(json!({ "enabled": true }))).await.unwrap().workflow;
    assert!(valid.enabled);
    let broken = json!({ "revision": 0, "ops": [{ "op": "add_node", "node": { "type": "workflow", "name": "Broken" } }] });
    rejects(service.patch(&valid.id, &broken).await, 400, "INVALID_WORKFLOW");
    assert_eq!(service.get(&valid.id).unwrap().nodes.len(), 2);
}

/// a schema-invalid replace is refused whole
#[rt::test]
async fn schema_invalid_replace_is_refused() {
    let dir = temp_dir("orq-wf-service-");
    let service = loaded(&dir.join("workflows.json")).await;
    let created = service.create(&request(json!({}))).await.unwrap().workflow;
    let moon = with(json::to_value(&created), json!({ "project": { "kind": "moon" } }));
    rejects(service.replace(&created.id, &json!({ "revision": 0, "workflow": moon })).await, 400, "INVALID_WORKFLOW");
    rejects(service.replace(&created.id, &json!({ "revision": 0 })).await, 400, "INVALID_REQUEST");
    assert_eq!(*service.get(&created.id).unwrap(), created);
}

/// limits: the workflow count and the definition size are LIMIT_EXCEEDED
#[rt::test]
async fn limits_are_enforced() {
    let dir = temp_dir("orq-wf-service-");
    let stamp = "2026-09-28T10:00:00.000Z";
    let many = (0..500).map(|i| {
        json!({
            "id": format!("wf-{i}"), "name": format!("W{i}"), "project": { "kind": "existing", "projectPath": "/w/ws/app" },
            "createdAt": stamp, "updatedAt": stamp
        })
    });
    let content = json!({ "version": 1, "workflows": many.collect::<Vec<_>>() }).to_string();
    let service = loaded(&dir.write("workflows.json", content)).await;
    assert_eq!(service.list().len(), 500);
    rejects(service.create(&request(json!({}))).await, 400, "LIMIT_EXCEEDED");
    rejects(service.duplicate("wf-0").await, 400, "LIMIT_EXCEEDED");

    let dir = temp_dir("orq-wf-service-");
    let small = loaded(&dir.join("workflows.json")).await;
    let created = small.create(&request(json!({}))).await.unwrap().workflow;
    let huge = json!([{ "op": "set_name", "name": "Big", "description": "x".repeat(2 * 1024 * 1024) }]);
    rejects(small.patch(&created.id, &json!({ "revision": 0, "ops": huge })).await, 400, "LIMIT_EXCEEDED");
}

/// duplicate: new ids for the workflow, blocks and connections; disabled; pins follow
#[rt::test]
async fn duplicate_gets_new_ids() {
    let dir = temp_dir("orq-wf-service-");
    let service = loaded(&dir.join("workflows.json")).await;
    let source = service.create(&request(json!({ "enabled": true }))).await.unwrap().workflow;
    let pin = json!({ "revision": 0, "ops": [{ "op": "set_pinned", "node": "Run", "output": { "ok": 1 } }] });
    let pinned = service.patch(&source.id, &pin).await.unwrap().workflow;
    let copy = service.duplicate(&source.id).await.unwrap().workflow;
    assert_ne!(copy.id, source.id);
    assert_eq!((copy.enabled, copy.revision), (false, 0));
    assert!(copy.nodes.iter().all(|node| !pinned.nodes.iter().any(|other| other.id == node.id)));
    let names = |workflow: &Workflow| workflow.nodes.iter().map(|node| node.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&copy), names(&pinned));
    let own = |id: &str| copy.nodes.iter().any(|node| node.id == id);
    assert!(copy.edges.iter().all(|edge| own(&edge.source) && own(&edge.target) && edge.id != pinned.edges[0].id));
    let run_id = &copy.nodes.iter().find(|node| node.name == "Run").unwrap().id;
    assert_eq!(json::to_value(&copy.pinned), json!({ run_id: { "ok": 1 } }));
    assert_eq!(service.list().len(), 2);
}

struct NoRuns;
impl RunSummaries for NoRuns {
    fn latest_for_workflow(&self, _workflow_id: &str) -> Option<WorkflowRunSummary> {
        None
    }
    fn active_for_workflow(&self, _workflow_id: &str) -> Vec<WorkflowRunSummary> {
        Vec::new()
    }
}
#[derive(Default)]
struct Published(RefCell<Vec<(String, String, Value)>>);
impl EventPublisher for Published {
    fn publish(&self, channel: &str, r#type: &str, payload: Value) {
        self.0.borrow_mut().push((channel.into(), r#type.into(), payload));
    }
}

/// events: upserted after every write, deleted after a delete; the bridge publishes summaries
#[rt::test]
async fn events_follow_every_write() {
    let dir = temp_dir("orq-wf-service-");
    let service = loaded(&dir.join("workflows.json")).await;
    let published = Rc::new(Published::default());
    publish_workflow_events(WorkflowEventsInput {
        service: &service,
        secrets: None,
        broadcaster: published.clone(),
        summarize: Rc::new(|workflow| Ok(build_workflow_summary(workflow, &WorkflowSummaryDeps::new(Rc::new(NoRuns))))),
    });
    let (changed, deleted) = (Rc::new(RefCell::new(Vec::new())), Rc::new(RefCell::new(Vec::new())));
    let seen = changed.clone();
    let off_changed = service.on_changed(Rc::new(move |w| seen.borrow_mut().push(format!("{}@{}", w.id, w.revision))));
    let seen = deleted.clone();
    service.on_deleted(Rc::new(move |id| seen.borrow_mut().push(id.to_owned())));

    let created = service.create(&request(json!({}))).await.unwrap().workflow;
    service.patch(&created.id, &set_name(0, "B")).await.unwrap();
    off_changed.off();
    service.duplicate(&created.id).await.unwrap();
    service.delete(&created.id, None, None).await.unwrap();

    assert_eq!(*changed.borrow(), [format!("{}@0", created.id), format!("{}@1", created.id)]);
    assert_eq!(*deleted.borrow(), [created.id.clone()]);
    let published = published.0.borrow();
    assert!(published.iter().all(|(channel, _, _)| channel == "workflows"));
    let types: Vec<&str> = published.iter().map(|(_, r#type, _)| r#type.as_str()).collect();
    assert_eq!(types, ["workflow.upserted", "workflow.upserted", "workflow.upserted", "workflow.deleted"]);
    let updated = &published[1].2["workflow"];
    assert_eq!((&updated["id"], &updated["name"], &updated["revision"]), (&json!(created.id), &json!("B"), &json!(1)));
    assert_eq!(published[3].2, json!({ "id": created.id }));
}
