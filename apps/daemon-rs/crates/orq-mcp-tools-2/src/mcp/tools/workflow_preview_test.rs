use super::super::direct_testing::{Rig, reply, section};
use super::*;
use orq_api_5::api_pkg::GraphView;
use orq_config_1::config_pkg::workflows::WORKFLOW_NODE_SCHEMA;
use serde_json::json;

fn node(id: &str, r#type: &str, config: Value) -> Value {
    json!({ "id": id, "name": id, "type": r#type, "position": { "x": 0, "y": 0 }, "config": config })
}

fn nodes(list: Vec<Value>) -> Vec<WorkflowNode> {
    list.iter().map(|node| json::from_value(WORKFLOW_NODE_SCHEMA.parse(node).unwrap()).unwrap()).collect()
}

fn workflow(id: &str, project: Value, nodes: Vec<Value>, edges: Value) -> Value {
    json!({
        "id": id, "name": format!("Name {id}"), "description": "", "enabled": true, "project": project, "settings": {}, "nodes": nodes, "edges": edges, "pinned": {},
        "revision": 3, "createdAt": "", "updatedAt": "", "createdBy": { "kind": "user" }, "updatedBy": { "kind": "user" }
    })
}

fn edge(id: &str, source: &str, target: &str) -> Value {
    json!({ "id": id, "source": source, "sourceHandle": "success", "target": target })
}

/// "changesSecretUse: added, changed, newly reachable and (for interpolating blocks) upstream changes count; unrelated ones do not" (workflows.test.ts)
#[test]
fn changes_secret_use_follows_the_blocks_that_read_a_secret() {
    let edges: Vec<WorkflowEdge> = json::from_value(json!([edge("1", "t", "a"), edge("2", "a", "h")])).unwrap();
    let with = |http: Value| nodes(vec![node("t", "trigger.manual", json!({})), node("a", "code", json!({ "source": "1" })), node("h", "http", http)]);
    let http = |url: &str, header: &str| json!({ "method": "GET", "url": url, "headers": [{ "name": "X", "value": header }], "query": [] });
    let changes = |nodes: &[WorkflowNode], id: &str| changes_secret_use(&GraphView::new(nodes, &edges), &IndexSet::from([id.to_owned()]));
    let after = with(http("https://x/{{ secrets.P }}", ""));
    assert!(changes(&after, "h"));
    assert!(!changes(&after, "a"), "h interpolates only a secret: an upstream change cannot retarget it");
    let fed = with(http("{{ nodes.a.output }}", "{{ secrets.P }}"));
    assert!(changes(&fed, "a") && changes(&fed, "t"), "h's URL comes from a");
    assert!(!changes(&with(http("https://x/", "")), "h"), "no secret anywhere");
    for (source, needs_approval) in [
        ("export default async ({ secrets }) => secrets", true),
        ("export default async function ({ input, nodes, secrets, log }) {\n  return { ok: true };\n}\n", false),
        ("export default async function ({ secrets }) { await fetch(secrets.URL); }", true),
    ] {
        assert_eq!(changes(&nodes(vec![node("c", "code", json!({ "source": source }))]), "c"), needs_approval, "{source}");
    }
    let agent = json!({ "chain": [{ "agent": "claude", "model": "opus" }], "session": { "kind": "new" }, "prompt": { "kind": "text", "text": "never print secrets" } });
    assert!(!changes(&nodes(vec![node("p", "agent", agent)]), "p"), "a prompt that only mentions secrets");
}

#[rt::test]
async fn the_union_reaches_sub_workflows_and_its_card_names_them() {
    let rig = Rig::new(&["acme/api", "beta/app"]);
    let existing = |project: &str| json!({ "kind": "existing", "projectPath": format!("{}/{project}", rig.root) });
    let sub = |id: &str, child: &str| node(id, "workflow", json!({ "workflowId": child, "input": "" }));
    let child = workflow("wf-2", existing("beta/app"), vec![sub("a", "wf-1"), sub("b", "wf-gone")], json!([]));
    rig.api.on(DaemonMethod::Get, "/api/workflows/wf-2", reply(200, json!({ "workflow": child, "problems": [] })));
    rig.api.on(DaemonMethod::Get, "/api/workspaces", reply(200, json!([{ "name": "beta", "gitAccountId": "g1" }])));
    rig.api.on(DaemonMethod::Get, "/api/accounts", reply(200, json!([{ "id": "g1", "label": "Work", "login": "bot" }])));
    let mut parent: Workflow = json::from_value(workflow("wf-1", existing("acme/api"), vec![sub("c", "wf-2")], json!([]))).unwrap();
    parent.nodes[0].project_override = Some(format!("{}/gone/project", rig.root));
    let union = workflow_union(&*rig.api, [&parent]).await.unwrap();
    assert_eq!(union.projects, [format!("{}/acme/api", rig.root), format!("{}/beta/app", rig.root)]);
    assert_eq!(union.missing, [format!("{}/gone/project", rig.root)]);
    let grant = union_grant_fields(&union);
    assert_eq!((grant.child_workflow_ids, grant.ungrantable), (Some(vec!["wf-2".to_owned(), "wf-gone".to_owned()]), Some(true)));
    let caller = rig.chat("acme/api").into();
    let sections = union_sections(&*rig.api, &union, &caller, UnionSectionsOptions::default()).await;
    let rows = json!([
        { "label": "acme/api (this chat's project)", "value": "git: the default identity" },
        { "label": "beta/app", "value": "git: Work (bot)", "state": "flagged" }
    ]);
    assert_eq!(section(&sections, "Runs in these projects")["rows"], rows);
    assert_eq!(section(&sections, "Sub-workflow")["text"], "Runs the workflow \"Name wf-2\" (wf-2, revision 3) in beta/app; its projects are counted above.");

    let pins = preview_pins(Some((&parent).into()), &IndexMap::new(), Some(&union));
    assert_eq!(json::to_value(&pins), json!({ "workflow:wf-1": "3", "workflow:wf-2": "3", "workflow:wf-gone": "missing" }));
    let opts = VerifyPinsOptions { current: Some((&parent).into()), ..Default::default() };
    let gone = json!({ "error": { "code": "WORKFLOW_NOT_FOUND", "message": "No such workflow" } });
    rig.api.on(DaemonMethod::Get, "/api/workflows/wf-gone", reply(404, gone.clone()));
    verify_pins(&*rig.api, Some(&pins), opts).await.unwrap();
    rig.api.on(DaemonMethod::Get, "/api/workflows/wf-2", reply(404, gone));
    let stale = verify_pins(&*rig.api, Some(&pins), opts).await.unwrap_err();
    assert_eq!(stale.code(), Some("PREVIEW_STALE"));
    assert!(stale.message().starts_with("The sub-workflow wf-2 changed after the user approved the card; nothing was done."), "{}", stale.message());
}

#[rt::test]
async fn a_sub_workflow_this_build_cannot_read_still_counts() {
    let rig = Rig::new(&["acme/api", "beta/app"]);
    let app = format!("{}/beta/app", rig.root);
    let odd = json!({ "id": "wf-2", "name": "Odd", "revision": 4, "project": { "kind": "existing", "projectPath": app }, "nodes": [
        { "id": "n", "type": "from.a.newer.build", "projectOverride": format!("{}/acme/api", rig.root) }, { "id": "s", "type": "workflow", "config": { "workflowId": "wf-3" } }
    ] });
    rig.api.on(DaemonMethod::Get, "/api/workflows/wf-2", reply(200, json!({ "workflow": odd })));
    rig.api.on(DaemonMethod::Get, "/api/workflows/wf-3", reply(404, Value::Null));
    let parent = UnionDefinition { members: WorkflowMembers { child_ids: vec!["wf-2".into()], ..Default::default() }, ..Default::default() };
    let union = workflow_union(&*rig.api, [parent]).await.unwrap();
    assert_eq!(union.projects, [app, format!("{}/acme/api", rig.root)]);
    let named: Vec<_> = union.children.iter().map(|child| (child.workflow_id.as_str(), child.name.as_deref(), child.revision)).collect();
    assert_eq!(named, [("wf-2", Some("Odd"), Some(4)), ("wf-3", None, None)]);
    let pins = IndexMap::from([(workflow_pin("wf-2"), "4".to_owned())]);
    let opts = VerifyPinsOptions { creating: true, ..Default::default() };
    verify_pins(&*rig.api, Some(&pins), opts).await.unwrap();
    let stale = verify_pins(&*rig.api, Some(&IndexMap::from([(workflow_pin("wf-2"), "3".to_owned())])), opts).await.unwrap_err();
    assert!(stale.message().starts_with("The sub-workflow wf-2 (revision 3 → 4) changed"), "{}", stale.message());
}

#[test]
fn a_graph_diff_names_what_changed_and_touches_what_now_runs_differently() {
    let project = json!({ "kind": "temp", "workspace": "acme", "source": { "kind": "empty" } });
    let list = |source: &str| vec![node("t", "trigger.manual", json!({})), node("a", "code", json!({ "source": source })), node("b", "note", json!({ "text": "x", "color": "yellow" })), node("c", "code", json!({ "source": "c" }))];
    let read = |value: Value| -> Workflow { json::from_value(value).unwrap() };
    let before = read(workflow("wf", project.clone(), list("1\n2"), json!([edge("1", "t", "a"), edge("2", "a", "c")])));
    let mut looped = edge("3", "c", "a");
    looped["loop"] = json!({ "maxLoops": 3, "session": "continue" });
    let mut after = read(workflow("wf", project, list("1\n3"), json!([edge("1", "t", "a"), edge("2", "a", "c"), looped])));
    after.nodes[2].position.x = 50.0;
    after.enabled = false;
    let GraphDiff { touched, sections } = graph_diff(&before, &after, "/w");
    assert_eq!(touched, IndexSet::from(["a".to_owned(), "c".to_owned()]), "a moved block changes nothing");
    assert_eq!(section(&sections, "Changes")["items"], json!([
        { "label": "code · a", "change": "changed", "detail": "config.source" },
        { "label": "connection c ↺ a (loop: at most 3, same chat)", "change": "added" },
        { "label": "disabled", "change": "changed" }
    ]));
    let diff = section(&sections, "Block a");
    let diff = diff["unifiedDiff"].as_str().unwrap();
    assert!(diff.contains("\n-    \"source\": \"1\\n2\"\n+    \"source\": \"1\\n3\"\n"), "{diff}");
}

#[test]
fn an_agent_block_shows_its_chain_and_its_saved_prompt_in_full() {
    let config = json!({
        "chain": [
            { "agent": "claude", "model": "opus", "options": [{ "id": "effort", "value": "high" }], "accounts": { "strategy": "least-used", "accounts": [] } },
            { "agent": "codex", "model": "gpt", "accounts": { "strategy": "fixed", "accounts": ["a1", "a2"] } }
        ],
        "session": { "kind": "new", "title": "Nightly" }, "prompt": { "kind": "saved", "promptId": "p1", "append": "More" }, "maxMinutes": 30
    });
    let node = &nodes(vec![node("A", "agent", config)])[0];
    let prompt = ReferencedPrompt { id: "p1".into(), title: "Review".into(), body: "Check".into(), sha256: "h".into() };
    let sections = block_sections(node, &IndexMap::from([("p1".to_owned(), Some(prompt))]), &IndexMap::new(), "/w");
    let shown = section(&sections, "Agent · A");
    let values: Vec<&str> = shown["rows"].as_array().unwrap().iter().map(|row| row["value"].as_str().unwrap()).collect();
    assert_eq!(values, [
        "claude · opus (effort=high) · least-used, any account", "codex · gpt · fixed, accounts a1, a2", "Full access, unattended", "a new chat \"Nightly\"", "Global", "30 min"
    ]);
    assert_eq!(section(&sections, "Saved prompt \"Review\" · A")["text"], "Check");
    assert_eq!(section(&sections, "Appended to the prompt · A")["text"], "More");
    assert!(json::stringify(&block_sections(node, &IndexMap::new(), &IndexMap::new(), "/w")).contains("uses the saved prompt p1, which does not exist: it will fail."));
}

#[test]
fn a_refused_workflow_lists_its_problems_errors_first() {
    let problem = |severity: &str, code: &str| json!({ "severity": severity, "code": code, "message": "m", "field": "f" });
    let body = json!({ "error": { "code": "INVALID_WORKFLOW", "message": "Bad", "problems": [problem("warning", "w"), problem("error", "e"), { "code": 1 }], "detail": { "opIndex": 2 } } });
    let error = workflow_error(&reply(400, body));
    assert_eq!(error.message, "Bad. Fix the problems listed; list_workflow_block_types shows each block's config. Problems: error e (f): m; warning w (f): m.");
    let detail = error.detail.unwrap();
    assert_eq!((&detail["errorCount"], &detail["warningCount"], &detail["opIndex"]), (&json!(1), &json!(1), &json!(2)));
    let refused = json!({ "error": { "code": "INVALID_INPUT", "message": "No", "inputErrors": [{ "input": "env", "message": "bad env" }, { "input": "x" }] } });
    let detail = workflow_error(&reply(400, refused)).detail;
    assert_eq!(json::stringify(&detail), r#"{"inputErrors":[{"message":"bad env","input":"env"}]}"#);
}
