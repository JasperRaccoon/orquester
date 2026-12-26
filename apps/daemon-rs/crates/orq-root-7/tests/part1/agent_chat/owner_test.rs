//! Port of apps/daemon/src/agent-chat/owner.test.ts
//!
//! `owner` on `POST /api/sessions` (workflows spec §5.10), at the route: no host exists, `create_session` is a fake that records what the
//! route handed it.
use crate::support::{FakeSessions, LOCAL, resolved, send, server, session};
use async_trait::async_trait;
use fastify::Fastify;
use orq_agent_chat_1::agent_chat::html_render_publish::PublishHtmlRenderInput;
use orq_agent_chat_5::agent_chat::service::{CreateAgentChatRequest, UploadAttachmentQuery};
use orq_api_5::api_pkg::SessionSummary;
use orq_api_agent_chat_13::api_pkg::agent_chat::HtmlRenderReference;
use orq_contracts_1::mcp::daemon_api_contract::{HtmlPreview, HtmlPreviewRequest, UploadAttachmentResponse};
use orq_mcp_6::mcp::daemon_api::ChatUploads;
use orq_root_7::daemon_index::{AgentChatRoutes, Services};
use rt::json::{Value, to_value};
use rt::stream::Readable;
use rt::testing::{TempDir, temp_dir};
use rt::{Result, fs};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

fn owner() -> Value {
    json!({ "kind": "workflow", "workflowId": "wf-1", "runId": "run-1", "nodeId": "node-1" })
}
fn with(mut object: Value, key: &str, value: impl Into<Value>) -> Value {
    object[key] = value.into();
    object
}

#[derive(Default)]
struct Chat {
    created: RefCell<Vec<CreateAgentChatRequest>>,
}
#[async_trait(?Send)]
impl ChatUploads for Chat {
    async fn upload_attachment(self: Rc<Self>, _: &str, _: UploadAttachmentQuery, _: Readable) -> Result<UploadAttachmentResponse> {
        unreachable!("no upload is made here")
    }
    async fn publish_html_render(self: Rc<Self>, _: PublishHtmlRenderInput) -> Result<HtmlRenderReference> {
        unreachable!("no page is published here")
    }
    async fn preview_html_render(self: Rc<Self>, _: HtmlPreviewRequest) -> Result<HtmlPreview> {
        unreachable!("no page is previewed here")
    }
}
#[async_trait(?Send)]
impl AgentChatRoutes for Chat {
    fn protected_pids(&self) -> Result<Vec<i64>> {
        Ok(Vec::new())
    }
    async fn create_session(self: Rc<Self>, req: CreateAgentChatRequest, order: i64) -> Result<SessionSummary> {
        self.created.borrow_mut().push(req.clone());
        let summary = session(json!({
            "id": "c1",
            "kind": "agent-chat",
            "refId": req.session.ref_id,
            "title": "Claude",
            "projectPath": req.session.project_path.unwrap_or_default(),
            "cwd": req.session.cwd.unwrap_or_default(),
            "order": order,
            "createdAt": "2026-09-28T00:00:00.000Z"
        }));
        Ok(SessionSummary { owner: req.session.owner, ..summary })
    }
}

struct Harness {
    chat: Rc<Chat>,
    app: Fastify,
    _root: TempDir,
}

async fn harness() -> Harness {
    let root = temp_dir("orquester-owner-");
    let workspaces_dir = root.join("workspaces");
    fs::mkdir(&workspaces_dir, fs::MkdirOptions::RECURSIVE).await.unwrap();
    let chat = Rc::new(Chat::default());
    let services = Services { sessions: Some(Rc::new(FakeSessions::default())), agent_chat: Some(chat.clone()), ..Services::default() };
    Harness { chat, app: server(resolved(&root.join("daemon"), &workspaces_dir), services, LOCAL), _root: root }
}

/// POST /api/sessions hands a valid owner to the chat create and returns it on the summary
#[rt::test]
async fn post_sessions_hands_a_valid_owner_to_the_chat_create_and_returns_it() {
    let h = harness().await;
    for owner in [owner(), with(owner(), "workflowId", "w".repeat(200))] {
        let sent = with(owner.clone(), "stray", 1);
        let res = send(&h.app, "POST", "/api/sessions", &json!({ "kind": "agent-chat", "refId": "claude", "projectPath": "/w/p", "owner": sent })).await;
        assert_eq!(res.status_code, 200, "{}", res.body());
        assert_eq!(res.json().unwrap()["owner"], owner);
        let created = to_value(&h.chat.created.borrow().last().unwrap().session.owner);
        assert_eq!(created, owner, "only the documented fields reach the service");
    }
    assert_eq!(h.chat.created.borrow().len(), 2);
    h.app.close().await.unwrap();
}

/// POST /api/sessions refuses a malformed owner with 400 INVALID_OWNER before anything is created
#[rt::test]
async fn post_sessions_refuses_a_malformed_owner_before_anything_is_created() {
    let h = harness().await;
    for owner in [with(owner(), "runId", ""), with(owner(), "kind", "cron"), json!("wf-1"), Value::Null] {
        let res = send(&h.app, "POST", "/api/sessions", &json!({ "kind": "agent-chat", "refId": "claude", "projectPath": "/w/p", "owner": owner })).await;
        assert_eq!(res.status_code, 400, "{owner}");
        assert_eq!(res.json().unwrap()["code"], "INVALID_OWNER");
    }
    assert_eq!(h.chat.created.borrow().len(), 0);
    h.app.close().await.unwrap();
}

/// POST /api/sessions refuses an owner on a terminal tab
#[rt::test]
async fn post_sessions_refuses_an_owner_on_a_terminal_tab() {
    let h = harness().await;
    let res = send(&h.app, "POST", "/api/sessions", &json!({ "kind": "shell", "refId": "sh", "owner": owner() })).await;
    assert_eq!(res.status_code, 400);
    assert_eq!(res.json().unwrap()["code"], "INVALID_OWNER");
    h.app.close().await.unwrap();
}

/// POST /api/sessions keeps a knowledge-indexer owner on the chat it creates
#[rt::test]
async fn post_sessions_keeps_a_knowledge_indexer_owner_on_the_chat_it_creates() {
    let h = harness().await;
    let owner = json!({ "kind": "knowledge-indexer", "runId": "kr_1" });
    let sent = with(owner.clone(), "nodeId", "dropped");
    let payload = json!({ "kind": "agent-chat", "refId": "claude", "projectPath": "/plugin/workers/w1", "owner": sent });
    let res = send(&h.app, "POST", "/api/sessions", &payload).await;
    assert_eq!(res.status_code, 200, "{}", res.body());
    assert_eq!(res.json().unwrap()["owner"], owner);
    assert_eq!(to_value(&h.chat.created.borrow()[0].session.owner), owner);
    h.app.close().await.unwrap();
}
