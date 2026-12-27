//! Port of apps/daemon/src/workflows/e2e-mcp.test.ts
//!
//! The MCP workflow tools against the REAL workflow routes and the REAL runtime: the authoring guide, dry-run validation, the revision-pinned run
//! and the run/output round trip.
use crate::support::*;
use fastify::{Fastify, FastifyOptions};
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_7::mcp::server::{McpDeps, register_mcp};
use rt::Result;

struct Daemon {
    dir: TempAppdir,
    h: Rc<Booted>,
    mcp: Fastify,
}
impl Daemon {
    async fn new() -> Self {
        let dir = temp_appdir(&["acme/api"]).await.unwrap();
        let h = boot(&dir.root, BootOptions::default()).await.unwrap();
        let mcp = Fastify::new(FastifyOptions::default());
        let api = h.api.clone();
        register_mcp(&mcp, McpDeps::new(move |_| api.clone()));
        mcp.ready().await.unwrap();
        Self { dir, h, mcp }
    }
    async fn close(self) {
        self.mcp.close().await.unwrap();
        self.h.close().await.unwrap();
        self.dir.cleanup().await.unwrap();
    }
    /// The public MCP request/response envelope against the real workflow daemon: a refusal is the tool's error.
    async fn try_call(&self, name: &str, args: Value) -> Result<Value> {
        let message = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": args } });
        let request = Inject::post("/mcp").header("accept", "application/json, text/event-stream").header("content-type", "application/json");
        let response = self.mcp.inject(request.json(&message)).await?;
        assert_eq!(response.status_code, 200, "{}", response.body());
        let mut envelope = response.json()?["result"].take();
        let mut result = envelope["structuredContent"].take();
        if envelope["isError"] == true {
            let detail = result.get_mut("detail").map(Value::take);
            return Err(ToolError { detail, ..ToolError::new(string(&result["code"]), string(&result["message"])) }.into());
        }
        Ok(result)
    }
    async fn call(&self, name: &str, args: Value) -> Value {
        self.try_call(name, args).await.unwrap_or_else(|error| panic!("{name}: {error}"))
    }
}

/// "the published Jira create and edit example stays valid on the real routes"
#[rt::test]
async fn the_published_example_stays_valid_on_the_real_routes() {
    let daemon = Daemon::new().await;
    let listed = daemon.call("list_workflow_block_types", json!({})).await;
    let guide = string(&listed["authoringGuide"]);
    let example = |re: &rt::Regex| {
        let found = re.exec(&guide).expect("the published guide includes runnable create and edit commands");
        rt::json::parse(found.get(1).unwrap()).unwrap()
    };
    let create_example = example(rt::re!(r"^create_workflow (\{.*\})$", "m"));
    let mut edit_example = example(rt::re!(r"^update_workflow (\{.*\})$", "m"));
    let created = daemon.call("create_workflow", create_example).await;
    assert_eq!(created["created"], true);
    assert_eq!(created["errorCount"], 0, "{}", created["problems"]);
    let id = string(&created["workflowId"]);
    edit_example["workflowId"] = json!(id);
    let updated = daemon.call("update_workflow", edit_example).await;
    assert_eq!(updated["errorCount"], 0, "{}", updated["problems"]);
    let saved = daemon.h.service.get(&id).unwrap();
    assert!(!saved.enabled, "the example is safe to save without firing it");
    assert_eq!(saved.revision, 1);
    daemon.call("delete_workflow", json!({ "workflowId": id, "confirm": true })).await;
    daemon.close().await;
}

/// "create_workflow and update_workflow {dryRun: true} validate on the real route and save nothing"
#[rt::test]
async fn a_dry_run_validates_on_the_real_route_and_saves_nothing() {
    let daemon = Daemon::new().await;
    let before = daemon.h.service.list().len();
    let project = json!({ "kind": "existing", "project": "acme/api" });
    let nodes = json!([{ "type": "trigger.manual", "name": "Go" }, { "type": "code", "name": "Work", "config": { "source": "export default () => 1" } }]);
    let edges = json!([{ "source": "Go", "target": "Work" }]);
    let minimal = json!({ "name": "Minimal", "project": project, "nodes": nodes, "edges": edges, "dryRun": true });
    let minimal = daemon.call("create_workflow", minimal).await;
    assert_eq!(minimal["valid"], true, "{}", minimal["problems"]);
    assert_eq!(minimal["saved"], false);
    let broken = json!([{ "type": "shell", "name": "Sh", "config": { "script": "echo {{ input }}" } }]);
    let broken = daemon.call("create_workflow", json!({ "name": "Broken", "project": project, "nodes": broken, "dryRun": true })).await;
    assert_eq!(broken["valid"], false);
    assert_eq!(daemon.h.service.list().len(), before, "a dry run saves nothing");
    let created = daemon.call("create_workflow", json!({ "name": "Edited", "project": project, "nodes": nodes, "edges": edges })).await;
    let id = string(&created["workflowId"]);
    let rename = json!([{ "op": "rename_node", "node": "Work", "to": "Renamed" }]);
    let dry = daemon.call("update_workflow", json!({ "workflowId": id, "revision": created["revision"], "ops": rename, "dryRun": true })).await;
    assert_eq!(dry["valid"], true, "{}", dry["problems"]);
    let saved = daemon.call("get_workflow", json!({ "workflowId": id, "node": "Work" })).await;
    assert_eq!(saved["node"]["name"], "Work", "a dry run leaves the stored node unchanged");
    assert_eq!(json!(daemon.h.service.get(&id).unwrap().revision), created["revision"], "a dry run saves nothing");
    daemon.call("delete_workflow", json!({ "workflowId": id, "confirm": true })).await;
    daemon.close().await;
}

/// "run_workflow waits for a real run and its stored output can be read by node name"
#[rt::test]
async fn run_workflow_waits_for_a_real_run_whose_output_is_read_by_node_name() {
    let daemon = Daemon::new().await;
    let created = daemon
        .call("create_workflow", json!({
            "name": "Doubler",
            "project": { "kind": "existing", "project": "acme/api" },
            "nodes": [
                { "type": "trigger.manual", "name": "Go" },
                { "type": "code", "name": "Double", "config": { "source": "export default ({ input }) => ({ doubled: input.input.n * 2 })" } },
            ],
            "edges": [{ "source": "Go", "target": "Double" }],
        }))
        .await;
    let id = string(&created["workflowId"]);
    let revision = created["revision"].as_i64().unwrap();
    let stale = daemon.try_call("run_workflow", json!({ "workflowId": id, "revision": revision + 1 })).await.unwrap_err();
    assert_eq!(stale.downcast_ref::<ToolError>().unwrap().code, "REVISION_CONFLICT");
    let args = json!({ "workflowId": id, "revision": revision, "input": { "n": 21 }, "wait": true, "timeoutSeconds": 60 });
    let ran = daemon.call("run_workflow", args).await;
    assert_eq!(ran["finished"], true, "{ran}");
    assert_eq!(ran["run"]["status"], "succeeded");
    let double = ran["blocks"].as_array().unwrap().iter().find(|block| block["name"] == "Double").unwrap();
    assert_eq!(double["output"], json!({ "doubled": 42 }));
    let run_id = string(&ran["run"]["runId"]);
    let runs = daemon.call("get_workflow_runs", json!({ "workflowId": id })).await;
    let ids: Vec<_> = runs["runs"].as_array().unwrap().iter().map(|row| string(&row["runId"])).collect();
    assert_eq!(ids, [run_id.clone()]);
    let one = daemon.call("get_workflow_runs", json!({ "runId": run_id, "nodeId": "Double" })).await;
    assert_eq!(one["output"], json!({ "doubled": 42 }));
    let stored = rt::json::to_value(&daemon.h.run_store.load(&run_id).await.unwrap());
    assert_eq!(stored["status"], "succeeded");
    daemon.close().await;
}
