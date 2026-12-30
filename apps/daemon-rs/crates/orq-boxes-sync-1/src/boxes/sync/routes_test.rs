//! Port of apps/daemon/src/boxes/sync/routes.test.ts
use super::*;
use fastify::{FastifyOptions, Inject, InjectResponse};
use orq_api_5::api_pkg::{BoxConfigChangeFile, BoxConfigChangeState};
use std::cell::RefCell;

type Decisions = Rc<RefCell<Vec<(String, BoxConfigChangeDecision)>>>;

fn set() -> BoxConfigChangeSet {
    rt::json::from_value(json!({
        "id": "c1",
        "boxId": "b1",
        "threadId": "t1",
        "createdAt": "2026-10-20T00:00:00.000Z",
        "decidedAt": null,
        "state": "pending",
        "files": [{ "path": "/h/CLAUDE.md", "change": "modified", "executable": false, "diff": "--- a\n+++ b", "truncated": false, "binary": false }]
    }))
    .unwrap()
}

struct FakeSync(Decisions);
#[async_trait(?Send)]
impl BoxConfigChanges for FakeSync {
    async fn list_changes(&self) -> Result<Vec<BoxConfigChangeSet>> {
        Ok(vec![set()])
    }
    async fn get_change(&self, id: &str) -> Result<BoxConfigChangeSet> {
        if id == "gone" {
            return Err(BoxSyncError::new("BOX_CONFIG_CHANGE_NOT_FOUND", "No such box config change.", 404).into());
        }
        Ok(set())
    }
    async fn decide(&self, id: &str, decision: BoxConfigChangeDecision) -> Result<BoxConfigChangeSet> {
        self.0.borrow_mut().push((id.to_owned(), decision));
        if id == "gone" {
            return Err(BoxSyncError::new("BOX_CONFIG_CHANGE_NOT_FOUND", "No such box config change.", 404).into());
        }
        let state = if decision == BoxConfigChangeDecision::Approve { BoxConfigChangeState::Approved } else { BoxConfigChangeState::Denied };
        Ok(BoxConfigChangeSet { state, ..set() })
    }
}

fn app(principal: Option<CallerPrincipal>) -> (Fastify, Decisions) {
    let decisions = Decisions::default();
    let server = Fastify::new(FastifyOptions::default());
    server.on_request(move |request, _reply| {
        if let Some(principal) = &principal {
            request.set("principal", principal.clone());
        }
        async { Ok(()) }
    });
    let sync = Rc::new(FakeSync(decisions.clone()));
    register_box_config_change_routes(&server, BoxConfigChangeRoutesDeps { sync, logger: Some(rt::console::silent()) });
    (server, decisions)
}

async fn decide(server: &Fastify, id: &str, decision: &str) -> InjectResponse {
    server.inject(Inject::post(box_routes::config_change(id)).json(&json!({ "decision": decision }))).await.unwrap()
}

/// list, read and decide as the user
#[rt::test]
async fn list_read_and_decide_as_the_user() {
    let (server, decisions) = app(None);
    let listed = server.inject(Inject::get(box_routes::CONFIG_CHANGES)).await.unwrap();
    assert_eq!(listed.status_code, 200);
    assert_eq!(listed.json().unwrap(), json!({ "changes": [set()] }));
    let read = server.inject(Inject::get(box_routes::config_change("c1"))).await.unwrap();
    assert_eq!((read.status_code, read.json().unwrap()), (200, json!({ "change": set() })));
    let unread = server.inject(Inject::get(box_routes::config_change("gone"))).await.unwrap();
    assert_eq!((unread.status_code, &unread.json().unwrap()["code"]), (404, &json!("BOX_CONFIG_CHANGE_NOT_FOUND")));
    let decided = decide(&server, "c1", "approve").await;
    assert_eq!(decided.status_code, 200);
    assert_eq!(decided.json().unwrap()["change"]["state"], "approved");
    assert_eq!(*decisions.borrow(), [("c1".to_owned(), BoxConfigChangeDecision::Approve)]);
    let missing = decide(&server, "gone", "deny").await;
    assert_eq!(missing.status_code, 404);
    assert_eq!(missing.json().unwrap()["code"], "BOX_CONFIG_CHANGE_NOT_FOUND");
    assert_eq!(decide(&server, "c1", "maybe").await.status_code, 400);
    server.close().await.unwrap();
}

/// agents and external MCP clients cannot decide
#[rt::test]
async fn agents_and_external_clients_cannot_decide() {
    for principal in [
        json!({ "kind": "agent", "threadId": "t1", "projectPath": "/w/p", "agent": "claude" }),
        json!({ "kind": "external", "credentialId": "x" }),
    ] {
        let (server, decisions) = app(Some(rt::json::from_value(principal).unwrap()));
        let response = decide(&server, "c1", "approve").await;
        assert_eq!(response.status_code, 403);
        assert_eq!(response.json().unwrap()["code"], "PERMISSION_DENIED");
        assert!(decisions.borrow().is_empty());
        server.close().await.unwrap();
    }
}
