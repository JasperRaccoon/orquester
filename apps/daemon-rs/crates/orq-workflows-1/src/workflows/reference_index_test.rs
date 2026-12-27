//! The cases of apps/daemon/src/workflows/reference-index.test.ts that use the index alone (the store and routes cases need crates
//! above this one).
use super::*;
use orq_config_3::config_pkg::parse_workflows_file;
use rt::json;
use serde_json::json;

fn node(id: &str, name: String, kind: &str, config: Value) -> Value {
    json!({ "id": id, "name": name, "type": kind, "position": { "x": 0, "y": 0 }, "config": config })
}
fn sub(id: &str, target: &str) -> Value {
    node(id, format!("Run {id}"), "workflow", json!({ "workflowId": target }))
}
/// With the model TS's cast fixture leaves out: the stored schema requires one.
fn ask(id: &str, prompt_id: &str) -> Value {
    let chain = json!([{ "agent": "claude", "model": "opus" }]);
    node(id, format!("Ask {id}"), "agent", json!({ "prompt": { "kind": "saved", "promptId": prompt_id }, "chain": chain }))
}
fn launch(id: &str, profile_id: &str) -> Value {
    let mut block = ask(id, "p1");
    block["config"]["profileId"] = profile_id.into();
    block
}
fn disabled(mut block: Value) -> Value {
    block["disabled"] = true.into();
    block
}

fn stored(id: &str, nodes: Vec<Value>) -> Rc<Workflow> {
    let mut all = vec![node("t", "Start".into(), "trigger.manual", json!({}))];
    all.extend(nodes);
    let stamp = "2026-10-16T10:00:00.000Z";
    let workflow = json!({
        "id": id, "name": id.to_uppercase(), "enabled": false, "revision": 0,
        "project": { "kind": "existing", "projectPath": format!("/w/acme/{id}") },
        "settings": {
            "overlap": "skip", "maxConcurrent": 2, "timezone": "UTC", "notify": { "onFailure": true, "onSuccess": false }, "keepFailedTempDays": 3
        },
        "nodes": all, "edges": [], "createdAt": stamp, "updatedAt": stamp
    });
    // As the definitions store reads it: the schema fills its defaults.
    let file = parse_workflows_file(&json!({ "version": 1, "workflows": [workflow] })).unwrap();
    assert!(file.rejected.is_empty(), "{:?}", file.rejected);
    Rc::new(file.workflows.into_iter().next().unwrap())
}

fn rebuild(index: &WorkflowReferenceIndex, workflows: &[Rc<Workflow>], unreadable: &[Value]) {
    index.rebuild(ReferenceIndexSource { workflows, unreadable, unavailable: None });
}
fn ids(answer: &CallersAnswer) -> Option<Vec<&str>> {
    answer.callers.as_ref().map(|callers| callers.iter().map(|caller| caller.workflow_id.as_str()).collect())
}
/// `<workflow>:<block>,<block>` per use.
fn uses(answer: &PromptUsesAnswer) -> Vec<String> {
    let blocks = |entry: &WorkflowReferenceUse| entry.nodes.iter().map(|node| node.id.as_str()).collect::<Vec<_>>().join(",");
    answer.workflows.iter().map(|entry| format!("{}:{}", entry.reference.workflow_id, blocks(entry))).collect()
}
fn says(reason: &Option<String>, text: &str) -> bool {
    reason.as_deref().is_some_and(|reason| reason.contains(text))
}

/// index: direct and transitive callers, cycles, calls each once; prompt uses with their blocks, a disabled block too
#[test]
fn callers_calls_and_prompt_uses() {
    let index = WorkflowReferenceIndex::new();
    let mut top = (*stored("top", vec![sub("c", "mid")])).clone();
    top.enabled = true;
    let code = node("code", "Code".into(), "code", json!({ "source": "p1", "prompt": { "kind": "saved", "promptId": "p1" } }));
    let workflows = [
        stored("leaf", vec![]),
        stored("mid", vec![sub("a", "leaf"), sub("b", "leaf")]),
        Rc::new(top),
        stored("loop1", vec![sub("d", "loop2")]),
        stored("loop2", vec![sub("e", "loop1"), disabled(ask("x", "p1")), ask("y", "p1")]),
        stored("other", vec![ask("z", "p2"), code]),
    ];
    rebuild(&index, &workflows, &[]);
    assert_eq!(index.calls("mid"), ["leaf"], "two blocks running one workflow: one call");
    assert!(index.calls("nope").is_empty());
    let leaf = index.callers("leaf");
    assert_eq!(ids(&leaf).unwrap(), ["mid", "top"], "nearest first, through others too");
    assert_eq!(
        json::to_value(&leaf.callers.unwrap()[1]),
        json!({ "workflowId": "top", "name": "TOP", "enabled": true, "revision": 0, "project": { "kind": "existing", "projectPath": "/w/acme/top" } })
    );
    assert_eq!(ids(&index.callers("top")).unwrap(), [""; 0]);
    assert_eq!(ids(&index.callers("loop1")).unwrap(), ["loop2"], "a cycle stops, never names the workflow itself");
    assert_eq!(ids(&index.callers("ghost")).unwrap(), [""; 0], "an id nobody runs");
    assert_eq!(index.callers_key("leaf").as_deref(), Some("mid,top"));
    assert_eq!(uses(&index.prompt_uses("p1")), ["loop2:x,y"], "agent blocks only; a disabled one counts");
    assert_eq!(index.prompt_uses("p1").unknown_reason, None);
    assert!(index.prompt_uses("p9").workflows.is_empty());
}

/// index fails closed: before a rebuild, while the file is unreadable, and for any id an unreadable record mentions
#[test]
fn fails_closed() {
    let index = WorkflowReferenceIndex::new();
    assert_eq!(index.callers("x").callers, None, "not loaded: unknown, never none");
    assert!(says(&index.callers("x").unknown_reason, "not loaded"));
    assert!(says(&index.prompt_uses("p").unknown_reason, "not loaded"));
    assert_eq!(index.callers_key("x"), None);
    let unavailable = Some("workflows.json could not be read (EACCES)");
    index.rebuild(ReferenceIndexSource { workflows: &[stored("a", vec![])], unreadable: &[], unavailable });
    assert_eq!(index.callers("a").callers, None);
    assert!(says(&index.prompt_uses("p").unknown_reason, "EACCES"));
    // Records a newer build wrote: whatever strings they hold may be references.
    let call = json!({ "type": "workflow.v2", "call": { "target": "mid" } });
    let future = json!({ "id": "future", "nodes": [call, { "type": "agent", "prompt": { "ref": "saved:p7" } }] });
    let workflows = [stored("child", vec![]), stored("mid", vec![sub("s", "child")]), stored("lone", vec![])];
    rebuild(&index, &workflows, &[future, json!("not even an object"), json!(42)]);
    assert_eq!(index.callers("mid").callers, None, "named by an unreadable record");
    assert_eq!(index.callers("child").callers, None, "its caller is named: it may be run through it");
    assert_eq!(ids(&index.callers("lone")).unwrap(), [""; 0], "an id no unreadable record mentions stays known");
    assert!(index.prompt_uses("p7").unknown_reason.is_some());
    assert_eq!(index.prompt_uses("p8").unknown_reason, None);
}

/// index: Agent Profile uses: agent blocks with a profileId, a disabled one too; re-targeted, deleted, and unknown when an
/// unreadable record names it
#[test]
fn profile_uses() {
    let index = WorkflowReferenceIndex::new();
    let code = node("c", "Code".into(), "code", json!({ "source": "", "profileId": "prof-1" }));
    let workflows = [
        stored("a", vec![launch("x", "prof-1"), disabled(launch("y", "prof-1"))]),
        stored("b", vec![launch("z", "prof-2"), ask("g", "p1"), code]),
    ];
    rebuild(&index, &workflows, &[]);
    assert_eq!(uses(&index.profile_uses("prof-1")), ["a:x,y"], "agent blocks only");
    assert_eq!(uses(&index.profile_uses("prof-2")), ["b:z"]);
    assert!(index.profile_uses("prof-9").workflows.is_empty());
    assert_eq!(uses(&index.prompt_uses("p1")), ["a:x,y", "b:z,g"], "prompt uses are unchanged beside them");
    let before = index.version();
    index.set(&stored("a", vec![launch("x", "prof-2")]));
    assert!(index.profile_uses("prof-1").workflows.is_empty(), "re-targeted: the old use is gone");
    assert_eq!(uses(&index.profile_uses("prof-2")), ["a:x", "b:z"], "a saved again keeps its place");
    index.delete("b");
    assert_eq!(uses(&index.profile_uses("prof-2")), ["a:x"]);
    assert_eq!(index.version(), before + 2);
    let future = json!({ "id": "future", "nodes": [{ "type": "agent", "launch": { "profile": "prof-7" } }] });
    rebuild(&index, &[stored("a", vec![])], &[future]);
    assert!(index.profile_uses("prof-7").unknown_reason.is_some(), "an unreadable record mentions it: unknown, never none");
    assert_eq!(index.profile_uses("prof-8").unknown_reason, None);
    assert!(says(&WorkflowReferenceIndex::new().profile_uses("prof-1").unknown_reason, "not loaded"));
}
