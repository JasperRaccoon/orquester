//! Port of apps/daemon/src/agent-tools/routes.test.ts
//!
//! The approval-card and agent-tools routes as the daemon mounts them (`create_server`, both transports): remote HTTP behind its bearer, the
//! unix socket without one; only a person writes (agent principals 403); no secret ever in a response, event or log line.
use crate::support::{LOCAL, REMOTE, call, resolved, send, server};
use async_trait::async_trait;
use fastify::{Fastify, FastifyOptions, Inject, InjectResponse, Payload};
use orq_agent_chat_1::agent_chat::html_render_publish::PublishHtmlRenderInput;
use orq_agent_chat_2::agent_chat::tool_approvals::{ToolApprovalHooks, ToolApprovalOpenInput};
use orq_agent_chat_5::agent_chat::service::UploadAttachmentQuery;
use orq_api_5::api_pkg::GrantScope;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentPrincipal, CallerPrincipal, HtmlRenderReference};
use orq_auth_1::agent_tools::approval_port::{AgentToolsRuntime, AgentToolsRuntimeDeps, AgentToolsTab, TabLike, create_agent_tools_runtime};
use orq_auth_1::agent_tools::routes::register_agent_tools_runtime_routes;
use orq_auth_1::agent_tools::service::NewAgentToolGrant;
use orq_auth_1::auth::testing::{TestAuthSessions, test_auth_sessions};
use orq_config_3::config_pkg::AgentToolGrantQuery;
use orq_contracts_1::mcp::daemon_api_contract::{HtmlPreview, HtmlPreviewRequest, UploadAttachmentResponse};
use orq_mcp_6::mcp::daemon_api::ChatUploads;
use orq_mcp_catalog_1::mcp::catalog::contract::ApprovalOutcome;
use orq_root_7::daemon_index::{AgentChatRoutes, CreateServerOptions, ResolvedPaths, ServerMode, Services};
use rt::Result;
use rt::abort::AbortController;
use rt::console::Logger;
use rt::json::{Value, from_value};
use rt::stream::Readable;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

/// The lines given to `log`.
#[derive(Default)]
struct Logged(RefCell<Vec<String>>);
impl Logger for Logged {
    fn log(&self, line: &str) {
        self.0.borrow_mut().push(line.to_owned());
    }
}

struct Harness {
    rt: Rc<AgentToolsRuntime>,
    /// `(channel, type, payload)`.
    published: Rc<RefCell<Vec<(String, String, Value)>>>,
    logged: Rc<Logged>,
    auth: TestAuthSessions,
    _base_dir: TempDir,
}

async fn runtime() -> Harness {
    let base_dir = temp_dir("orq-agent-tools-routes-");
    let published: Rc<RefCell<Vec<(String, String, Value)>>> = Rc::default();
    let logged = Rc::new(Logged::default());
    let events = published.clone();
    let rt = create_agent_tools_runtime(AgentToolsRuntimeDeps {
        base_dir: base_dir.path().to_owned(),
        publish: Rc::new(move |channel, r#type, payload| events.borrow_mut().push((channel.to_owned(), r#type.to_owned(), payload))),
        on_approvals_changed: Rc::new(|_| {}),
        tab: Rc::new(|id| (id == "t1").then(|| AgentToolsTab { project_path: "/w/ws/p".into(), tab: TabLike::default() })),
        agent_of: Rc::new(|_| Some("claude".into())),
        api: Rc::new(|| None),
        project_exists: None,
        logger: Some(logged.clone()),
        clock: None,
        timeout_ms: None,
    });
    rt.load().await;
    Harness { rt, published, logged, auth: test_auth_sessions().await, _base_dir: base_dir }
}

struct Chat;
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
impl AgentChatRoutes for Chat {
    fn protected_pids(&self) -> Result<Vec<i64>> {
        Ok(Vec::new())
    }
}

impl Harness {
    fn server(&self, options: CreateServerOptions) -> Fastify {
        let root = "/nonexistent-orquester-agent-tools-test";
        let services = Services {
            auth_sessions: Some(self.auth.auth_sessions.clone()),
            agent_tools_runtime: RefCell::new(Some(self.rt.clone())),
            agent_chat: Some(Rc::new(Chat)),
            ..Services::default()
        };
        server(ResolvedPaths { base_dir: root.into(), ..resolved(root, root) }, services, options)
    }
    /// With the owner's bearer.
    async fn authed(&self, app: &Fastify, request: Inject) -> InjectResponse {
        app.inject(request.header("authorization", self.auth.bearer.as_str())).await.unwrap()
    }
}

fn routes() -> [(&'static str, &'static str, Option<Value>); 7] {
    [
        ("GET", "/api/agent-tools", None),
        ("DELETE", "/api/agent-tools/grants", None),
        ("DELETE", "/api/agent-tools/grants/g1", None),
        ("GET", "/api/sessions/t1/agent-tools", None),
        ("GET", "/api/sessions/t1/tool-approvals", None),
        ("GET", "/api/sessions/t1/tool-approvals/a1", None),
        ("POST", "/api/sessions/t1/tool-approvals/a1", Some(json!({ "decision": "approve" }))),
    ]
}

async fn request(app: &Fastify, method: &str, url: &str, payload: Option<&Value>) -> InjectResponse {
    match payload {
        Some(payload) => send(app, method, url, payload).await,
        None => call(app, method, url).await,
    }
}

/// remote HTTP: every route is behind the bearer; with it they answer
#[rt::test]
async fn remote_http_every_route_is_behind_the_bearer_with_it_they_answer() {
    let h = runtime().await;
    let app = h.server(REMOTE);
    for (method, url, payload) in routes() {
        let res = request(&app, method, url, payload.as_ref()).await;
        assert_eq!(res.status_code, 401, "{method} {url} without the bearer");
    }
    let settings = h.authed(&app, Inject::get("/api/agent-tools")).await;
    assert_eq!(settings.status_code, 200);
    assert_eq!(settings.json().unwrap(), json!({ "grants": [] }));
    let chat = h.authed(&app, Inject::get("/api/sessions/t1/agent-tools")).await;
    assert_eq!(chat.json().unwrap(), json!({ "threadId": "t1", "agent": "claude", "workflowOwned": false, "grants": [] }));
    assert_eq!(h.authed(&app, Inject::get("/api/sessions/zz/agent-tools")).await.status_code, 404);
    assert_eq!(h.authed(&app, Inject::get("/api/sessions/t1/tool-approvals")).await.status_code, 200);
    app.close().await.unwrap();
    h.rt.shutdown().await;
}

fn grant(scope: GrantScope) -> NewAgentToolGrant {
    NewAgentToolGrant {
        family: "desktops".into(),
        scope,
        project_path: "/w/ws/p".into(),
        thread_id: "t1".into(),
        target_project_path: None,
        workflow_id: None,
    }
}

/// both transports: a card answered over the socket or HTTP; secrets never in a response, event or log; revocation over HTTP
#[rt::test]
async fn both_transports_answer_cards_leak_no_secret_and_revoke_grants() {
    let h = runtime().await;
    let (local, remote) = (h.server(LOCAL), h.server(REMOTE));
    let secret = "ghp_SECRET_VALUE_NEVER_SHOWN_123";
    // The removed toolset writes are gone on both transports (every tool is on in every chat).
    for (app, authorized) in [(&local, false), (&remote, true)] {
        for (url, payload) in [
            ("/api/agent-tools/settings", json!({ "revision": 0, "enabled": false })),
            ("/api/sessions/t1/agent-tools", json!({ "toolsets": { "notes": false } })),
        ] {
            let request = Inject::put(url).json(&payload);
            let res = if authorized { h.authed(app, request).await } else { app.inject(request).await.unwrap() };
            assert_eq!(res.status_code, 404);
        }
    }

    // A card with a secret field, answered over HTTP.
    let card = ToolApprovalOpenInput {
        thread_id: "t1".into(),
        tool: "set_workflow_secret".into(),
        kind: from_value(json!("admin")).unwrap(),
        family: from_value(json!("workflow-secrets")).unwrap(),
        title: "Claude wants to set the workflow secret DEPLOY_TOKEN".into(),
        scope: from_value(json!({ "label": "Workflow deploy" })).unwrap(),
        reason: None,
        sections: from_value(json!([{ "kind": "fields", "rows": [{ "label": "Secret", "value": "DEPLOY_TOKEN", "state": "asked" }] }])).unwrap(),
        secret_fields: from_value(json!([{ "key": "value", "label": "DEPLOY_TOKEN" }])).unwrap(),
        grant_options: Vec::new(),
        remember_option: None,
    };
    let waiting = h.rt.approvals.open(card, AbortController::new().signal(), ToolApprovalHooks::default());
    let card = h.rt.approvals.list("t1").into_iter().next().unwrap();
    let url = format!("/api/sessions/t1/tool-approvals/{}", card.approval_id);
    let answered = h.authed(&remote, Inject::post(&url).json(&json!({ "decision": "approve", "secrets": { "value": secret } }))).await;
    assert_eq!(answered.status_code, 200);
    let ApprovalOutcome::Approved(outcome) = waiting.await.unwrap() else { panic!("approved") };
    assert_eq!(outcome.secrets.unwrap()["value"], secret, "the value reaches the waiting call");
    let twice = send(&local, "POST", &url, &json!({ "decision": "deny" })).await;
    assert_eq!(twice.status_code, 409);
    let everything = format!("{} {} {:?} {:?}", answered.body(), twice.body(), h.published.borrow(), h.logged.0.borrow());
    assert!(!everything.contains(secret), "never in a response, an event or a log line");
    assert!(h.published.borrow().iter().any(|(_, r#type, _)| r#type == "agentChat.toolApproval"));
    assert_eq!(h.logged.0.borrow().iter().filter(|line| line.contains("[tool-approvals]")).count(), 1, "one line per decision");

    // Grants: revoke one, revoke all.
    let grant_id = h.rt.tools.add_grant(&grant(GrantScope::Project), None).unwrap();
    let query = AgentToolGrantQuery {
        family: "desktops".into(),
        caller_runtime_mode: "full-access".into(),
        workflow_owned: false,
        thread_id: "t1".into(),
        project_path: "/w/ws/p".into(),
        projects: vec!["/w/ws/p".into()],
        ..Default::default()
    };
    assert!(h.rt.tools.find_grant(&query).is_some());
    let one = format!("/api/agent-tools/grants/{grant_id}");
    assert_eq!(h.authed(&remote, Inject::delete(&one)).await.status_code, 204);
    assert!(h.published.borrow().iter().any(|(channel, r#type, _)| channel == "agent-tools" && r#type == "agentTools.changed"));
    assert!(h.rt.tools.find_grant(&query).is_none(), "revoked: the next call cards again");
    assert_eq!(h.authed(&remote, Inject::delete(&one)).await.status_code, 404);
    h.rt.tools.add_grant(&grant(GrantScope::Chat), None).unwrap();
    let all = call(&local, "DELETE", "/api/agent-tools/grants?threadId=t1").await;
    assert_eq!(all.json().unwrap(), json!({ "revoked": 1 }));
    local.close().await.unwrap();
    remote.close().await.unwrap();
    h.rt.shutdown().await;
}

/// agent principals are refused on every write and on card answers (403); reads stay open
#[rt::test]
async fn agent_principals_are_refused_on_every_write_and_on_card_answers() {
    let h = runtime().await;
    let app = Fastify::new(FastifyOptions::default());
    app.on_request(|request, _| {
        let agent = AgentPrincipal { thread_id: "t1".into(), project_path: "/w/ws/p".into(), ..AgentPrincipal::default() };
        request.set("principal", CallerPrincipal::Agent(agent));
        async { Ok(Payload::Undefined) }
    });
    register_agent_tools_runtime_routes(&app, &h.rt);
    for (method, url, payload) in routes() {
        let res = request(&app, method, url, payload.as_ref()).await;
        if method == "GET" {
            assert_ne!(res.status_code, 403, "{url} is a read");
        } else {
            assert_eq!(res.status_code, 403, "{method} {url}");
            assert_eq!(res.json().unwrap()["error"]["code"], "PERMISSION_DENIED");
        }
    }
    assert!(h.rt.tools.snapshot().grants.is_empty(), "nothing changed");
    app.close().await.unwrap();
    h.rt.shutdown().await;
}
