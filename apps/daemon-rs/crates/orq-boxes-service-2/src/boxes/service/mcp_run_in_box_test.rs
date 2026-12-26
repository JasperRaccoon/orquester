//! Port of apps/daemon/src/boxes/service/mcp-run-in-box.test.ts
//!
//! "Run in box" for Agent config's MCP servers: the list comes from each agent's snapshot, the switches from box-mcp.json, and a PUT changes one switch
//! while keeping everything else.
use super::*;
use fastify::{Inject, InjectResponse};
use rt::testing::{TempDir, temp_dir};
use serde_json::json;

fn snapshot_of(agent: AgentProfileAgentId) -> BoxMcpAgentSnapshot {
    let snapshot = |installed: bool, items: &[(&str, &str)]| BoxMcpAgentSnapshot {
        installed,
        items: items.iter().map(|(kind, name)| BoxMcpAgentItem { kind: (*kind).into(), name: (*name).into() }).collect(),
    };
    match agent {
        AgentProfileAgentId::Claude => snapshot(true, &[("mcp", "github"), ("skill", "review"), ("mcp", "postgres")]),
        AgentProfileAgentId::Codex => snapshot(true, &[("mcp", "github")]),
        AgentProfileAgentId::Grok => snapshot(false, &[("mcp", "ignored")]),
        _ => BoxMcpAgentSnapshot::default(),
    }
}

struct Harness {
    app: Fastify,
    file: String,
    _dir: TempDir,
}

fn harness(enabled: bool) -> Harness {
    let dir = temp_dir("orq-box-mcp-");
    let file = dir.join("box-mcp.json");
    let app = Fastify::default();
    let deps = BoxMcpRunInBoxDeps {
        file: file.clone(),
        snapshot: Rc::new(|agent| Box::pin(async move { Ok(snapshot_of(agent)) })),
        write_json: Rc::new(|path, value| Box::pin(async move { rt::fs::write_file(&path, json::stringify(&value)).await })),
        enabled: Rc::new(move || enabled),
        logger: None,
    };
    register_box_mcp_run_in_box_routes(&app, deps);
    Harness { app, file, _dir: dir }
}

impl Harness {
    async fn write(&self, value: Value) {
        rt::fs::write_file(&self.file, json::stringify(&value)).await.unwrap();
    }
    async fn stored(&self) -> Value {
        json::parse(&rt::fs::read_file_to_string(&self.file).await.unwrap()).unwrap()
    }
    async fn put(&self, body: Value) -> InjectResponse {
        self.app.inject(Inject::put(box_routes::MCP_RUN_IN_BOX).json(&body)).await.unwrap()
    }
}

/// GET lists every installed agent's MCP servers with their switch
#[rt::test]
async fn get_lists_the_servers_with_their_switch() {
    let harness = harness(true);
    harness.write(json!({ "version": 1, "agents": { "claude": { "postgres": { "runInBox": true } } }, "extra": 1 })).await;
    let response = harness.app.inject(Inject::get(box_routes::MCP_RUN_IN_BOX)).await.unwrap();
    assert_eq!(response.status_code, 200);
    assert_eq!(
        response.json().unwrap()["servers"],
        json!([
            { "name": "github", "agent": "claude", "runInBox": false },
            { "name": "postgres", "agent": "claude", "runInBox": true },
            { "name": "github", "agent": "codex", "runInBox": false }
        ])
    );
    harness.app.close().await.unwrap();
}

/// PUT sets one switch and keeps unknown fields
#[rt::test]
async fn put_sets_one_switch_and_keeps_unknown_fields() {
    let harness = harness(true);
    harness.write(json!({ "version": 1, "agents": { "claude": { "postgres": { "runInBox": true, "note": "x" } } }, "extra": 1 })).await;
    let response = harness.put(json!({ "agent": "codex", "name": "github", "runInBox": true })).await;
    assert_eq!(response.status_code, 200, "{}", response.body());
    let answer = response.json().unwrap();
    let codex = answer["servers"].as_array().unwrap().iter().find(|server| server["agent"] == "codex");
    assert_eq!(codex, Some(&json!({ "name": "github", "agent": "codex", "runInBox": true })));
    let stored = harness.stored().await;
    assert_eq!(stored["extra"], 1);
    assert_eq!(stored["agents"]["claude"]["postgres"], json!({ "runInBox": true, "note": "x" }));
    assert_eq!(stored["agents"]["codex"]["github"], json!({ "runInBox": true }));
    let disabled = harness.put(json!({ "agent": "codex", "name": "github", "runInBox": false })).await;
    assert_eq!(disabled.status_code, 200);
    assert_eq!(harness.stored().await["agents"]["codex"]["github"]["runInBox"], false);
    harness.app.close().await.unwrap();
}

/// PUT is refused while the plugin is off and for a bad body
#[rt::test]
async fn put_is_refused_while_off_and_for_a_bad_body() {
    let off = harness(false);
    let refused = off.put(json!({ "agent": "claude", "name": "github", "runInBox": true })).await;
    assert_eq!(refused.status_code, 409);
    assert_eq!(refused.json().unwrap()["code"], "BOXES_DISABLED");
    off.app.close().await.unwrap();

    let on = harness(true);
    for body in [
        json!({ "agent": "opencode", "name": "github", "runInBox": true }),
        json!({ "agent": "grok", "name": "", "runInBox": false }),
        json!({ "agent": "grok", "name": "a\nb", "runInBox": false }),
        json!({ "agent": "grok", "name": "x", "runInBox": "yes" }),
        Value::Null,
    ] {
        let bad = Inject::put(box_routes::MCP_RUN_IN_BOX).header("content-type", "application/json").payload(json::stringify(&body));
        let bad = on.app.inject(bad).await.unwrap();
        assert_eq!(bad.status_code, 400);
        assert_eq!(bad.json().unwrap()["code"], "BOX_INVALID_REQUEST");
    }
    on.app.close().await.unwrap();
}
