//! Port of apps/daemon/src/mcp/principal.test.ts
//!
//! The principal plumbing (unified MCP design 2026-10-15; `principal.rs` of the API crate): the token rules (at least 128 bits, single use, 30
//! s, released by the minter), the hook on BOTH apps (no header = user; a bad token = 401, never user; the header never reaches a route), the
//! in-process client minting per request, the external `/mcp` transport's `external {credentialId}`, and the remote stripping of socket-trusted
//! fields.
use crate::assert_matches_re;
use crate::support::{EmptyRegistry, InertSessions, NoAgentAccounts, USERNAME, body, chat_route_deps, server, unasked};
use async_trait::async_trait;
use fastify::{Fastify, FastifyOptions, Inject, InjectResponse};
use orq_agent_chat_1::agent_chat::html_render_publish::PublishHtmlRenderInput;
use orq_agent_chat_2::agent_chat::host_client::{HostClient, HostJsonInit, HostJsonResponse, HostOpenInit, HostStream};
use orq_agent_chat_3::agent_chat::proxy_routes::AgentChatRouteDeps;
use orq_agent_chat_5::agent_chat::service::UploadAttachmentQuery;
use orq_agent_chat_6::agent_chat::lineage_routes::{LineageRouteService, principal_of};
use orq_api_5::api_pkg::{SessionLineageResponse, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentPrincipal, CallerPrincipal, HtmlRenderReference, MergeBackActionResponse, MergeBackDelivery, MergeBackResponse, PRINCIPAL_TOKEN_HEADER,
    PRINCIPAL_TOKEN_INVALID,
};
use orq_auth_1::auth::testing::{TestAuthSessions, test_auth_sessions};
use orq_contracts_1::mcp::daemon_api_contract::{
    DaemonApi, DaemonMethod, DaemonRequestOptions, HtmlPreview, HtmlPreviewRequest, UploadAttachmentResponse,
};
use orq_mcp_3::mcp::fixtures::chat_summary;
use orq_mcp_6::mcp::daemon_api::{ChatUploads, InjectDaemonApi, InjectDaemonApiOptions};
use orq_mcp_6::mcp::principal::{external_credential_id, mint_principal_token, register_principal_hook, resolve_principal_token};
use orq_root_3::broadcaster::Broadcaster;
use orq_root_7::daemon_index::{AgentChatRoutes, CreateServerOptions, ServerMode, Services};
use rt::Result;
use rt::json::Value;
use rt::stream::Readable;
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

fn agent() -> CallerPrincipal {
    CallerPrincipal::Agent(AgentPrincipal {
        thread_id: "t1".into(),
        project_path: "/w/acme/api".into(),
        agent: Some("claude".into()),
        title: Some("T".into()),
        ..Default::default()
    })
}
fn external(credential_id: &str) -> CallerPrincipal {
    CallerPrincipal::External { credential_id: Some(credential_id.into()) }
}

/// tokens: ≥ 128 bits of base64url, distinct, single use, released by the minter, expired after the TTL
#[rt::test(paused)]
async fn tokens_are_long_distinct_single_use_released_by_the_minter_and_expire() {
    let a = mint_principal_token(&agent());
    let b = mint_principal_token(&agent());
    assert_ne!(a.token, b.token);
    assert_matches_re!(a.token, "^[A-Za-z0-9_-]+$");
    assert!(rt::base64::decode(&a.token).len() >= 16);
    assert_eq!(resolve_principal_token(&a.token), Some(agent()));
    assert_eq!(resolve_principal_token(&a.token), None, "consumed on its first resolve");
    b.release();
    assert_eq!(resolve_principal_token(&b.token), None, "released by the minter");
    a.release();
    assert_eq!(resolve_principal_token("not-a-token"), None);

    rt::time::mock_now(1_000_000);
    let late = mint_principal_token(&agent());
    rt::time::advance(30_000).await;
    assert_eq!(resolve_principal_token(&late.token), None, "expired");
    late.release();
}

/// a minted principal is a copy: changing the minter's object changes nothing a route reads
#[test]
fn a_minted_principal_is_a_copy() {
    let mut mine = AgentPrincipal { thread_id: "t1".into(), ..Default::default() };
    let minted = mint_principal_token(&CallerPrincipal::Agent(mine.clone()));
    mine.thread_id = "someone-else".into();
    let Some(CallerPrincipal::Agent(read)) = resolve_principal_token(&minted.token) else { panic!("an agent") };
    assert_eq!(read.thread_id, "t1");
    minted.release();
}

/// What the route saw of each request: its principal, and the principal header.
type Seen = Rc<RefCell<Vec<(CallerPrincipal, Option<String>)>>>;

fn hooked_app() -> (Fastify, Seen) {
    let app = Fastify::new(FastifyOptions::default());
    register_principal_hook(&app);
    let seen = Seen::default();
    let noted = seen.clone();
    app.get("/api/who", move |request, _reply| {
        let header = request.header(PRINCIPAL_TOKEN_HEADER);
        noted.borrow_mut().push((principal_of(&request).expect("stamped"), header));
        async { Ok(json!({ "ok": true })) }
    });
    (app, seen)
}

/// the hook: no header is the user; a live token is its principal and the header never reaches the route; a bad token is 401, never the user
#[rt::test]
async fn the_hook_stamps_the_user_or_the_tokens_principal_and_refuses_a_bad_token() {
    let (app, seen) = hooked_app();
    let who = async |token: Option<&str>| {
        let request = Inject::get("/api/who");
        let request = match token {
            Some(token) => request.header(PRINCIPAL_TOKEN_HEADER, token),
            None => request,
        };
        app.inject(request).await.unwrap()
    };
    assert_eq!(who(None).await.status_code, 200);
    let minted = mint_principal_token(&agent());
    assert_eq!(who(Some(&minted.token)).await.status_code, 200);
    // The same token again (replayed), an unknown one, an empty one.
    for token in [minted.token.as_str(), "AAAAAAAAAAAAAAAAAAAAAA", ""] {
        let refused = who(Some(token)).await;
        assert_eq!(refused.status_code, 401, "token {token:?}");
        assert_eq!(body(&refused)["code"], PRINCIPAL_TOKEN_INVALID);
        assert!(token.is_empty() || !refused.body().contains(token), "the token is never echoed");
    }
    minted.release();
    assert_eq!(*seen.borrow(), [(CallerPrincipal::User, None), (agent(), None)]);
    app.close().await.unwrap();
}

/// InjectDaemonApi forwards agent and external principals without changing plain user calls
#[rt::test]
async fn the_in_process_client_forwards_agent_and_external_principals() {
    let (app, seen) = hooked_app();
    let api = InjectDaemonApi::new(InjectDaemonApiOptions::new(&app, Rc::new(Broadcaster::new()), "/", "/"));
    for principal in [Some(agent()), Some(external("cred_x")), None] {
        let options = DaemonRequestOptions { principal, ..Default::default() };
        assert_eq!(api.request(DaemonMethod::Get, "/api/who", options).await.unwrap().status, 200);
    }
    let principals: Vec<_> = seen.borrow().iter().map(|(principal, _)| principal.clone()).collect();
    assert_eq!(principals, [agent(), external("cred_x"), CallerPrincipal::User]);
    app.close().await.unwrap();
}

/// the external credential id names the identity, never the secret, and is stable
#[test]
fn the_external_credential_id_names_the_identity_and_is_stable() {
    let id = external_credential_id(Some("admin"));
    assert_eq!(id, external_credential_id(Some("admin")));
    assert_ne!(id, external_credential_id(Some("other")));
    assert_matches_re!(id, "^cred_[0-9a-f]{24}$");
    assert!(!id.contains("admin"));
}

// Both apps, through the daemon's own create_server (inject only: nothing listens).

/// The principal of every request that reached a route, with its url.
type Principals = Rc<RefCell<Vec<(String, CallerPrincipal)>>>;

fn daemon_app(auth: &TestAuthSessions, mode: ServerMode, services: Services) -> (Fastify, Principals) {
    let services = Services { auth_sessions: Some(auth.auth_sessions.clone()), ..services };
    let app = server("/nonexistent-orquester-principal-test", services, CreateServerOptions::new(mode == ServerMode::Remote, mode));
    let principals = Principals::default();
    let noted = principals.clone();
    app.pre_handler(move |request, _reply| {
        noted.borrow_mut().push((request.url().to_owned(), principal_of(&request).expect("stamped")));
        async { Ok(()) }
    });
    (app, principals)
}

/// The app's own way in: a session token on the remote transport, nothing on the socket.
fn signed(request: Inject, auth: &TestAuthSessions, mode: ServerMode) -> Inject {
    if mode == ServerMode::Remote { request.header("authorization", auth.bearer.as_str()) } else { request }
}

/// both apps resolve principals: the socket app and the HTTP app (behind its bearer); a bad token is 401 on each
#[rt::test]
async fn both_apps_resolve_principals_and_refuse_a_bad_token() {
    let auth = test_auth_sessions().await;
    let get = || Inject::get("/api/sessions");
    for mode in [ServerMode::Local, ServerMode::Remote] {
        let services = Services { sessions: Some(InertSessions::listing(vec![chat_summary()])), ..Default::default() };
        let (app, principals) = daemon_app(&auth, mode, services);
        let send = async |request: Inject| app.inject(request).await.unwrap();
        let minted = mint_principal_token(&agent());
        let ok = send(signed(get(), &auth, mode).header(PRINCIPAL_TOKEN_HEADER, minted.token.as_str())).await;
        assert_eq!(ok.status_code, 200, "{}", ok.body());
        minted.release();
        assert_eq!(send(signed(get(), &auth, mode)).await.status_code, 200);
        let bad = send(signed(get(), &auth, mode).header(PRINCIPAL_TOKEN_HEADER, "forged")).await;
        assert_eq!(bad.status_code, 401);
        assert_eq!(body(&bad)["code"], PRINCIPAL_TOKEN_INVALID);
        let resolved: Vec<_> = principals.borrow().iter().map(|(_, principal)| principal.clone()).collect();
        assert_eq!(resolved, [agent(), CallerPrincipal::User]);
        if mode == ServerMode::Remote {
            // An unauthenticated request never reaches the registry: the bearer hook answers first.
            let anonymous = send(get().header(PRINCIPAL_TOKEN_HEADER, "forged")).await;
            assert_eq!(body(&anonymous)["code"], "UNAUTHORIZED");
        }
        app.close().await.unwrap();
    }
}

/// the external /mcp acts as external {credentialId} on every daemon call; the /mcp request itself and a direct REST call are the user's
#[rt::test]
async fn the_external_mcp_acts_as_external_on_every_daemon_call() {
    let auth = test_auth_sessions().await;
    let services = Services {
        sessions: Some(InertSessions::listing(vec![chat_summary()])),
        registry: Some(Rc::new(EmptyRegistry)),
        agent_accounts: Some(Rc::new(NoAgentAccounts)),
        ..Default::default()
    };
    let (app, principals) = daemon_app(&auth, ServerMode::Remote, services);
    let call = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "list_sessions", "arguments": {} } });
    let request = Inject::post("/mcp").header("accept", "application/json, text/event-stream").json(&call);
    let res = app.inject(signed(request, &auth, ServerMode::Remote)).await.unwrap();
    assert_eq!(res.status_code, 200, "{}", res.body());
    assert_eq!(body(&res)["result"].get("isError"), None, "{}", res.body());
    app.inject(signed(Inject::get("/api/sessions"), &auth, ServerMode::Remote)).await.unwrap();
    let principals = principals.borrow().clone();
    assert_eq!(principals[0], ("/mcp".to_owned(), CallerPrincipal::User));
    let inner = &principals[1..principals.len() - 1];
    let caller = external(&external_credential_id(Some(USERNAME)));
    assert!(!inner.is_empty() && inner.iter().all(|(_, principal)| *principal == caller), "{inner:?}");
    assert_eq!(principals.last().unwrap().1, CallerPrincipal::User, "a direct REST call with the bearer is the user");
    app.close().await.unwrap();
}

/// The chat `s1` on a host that accepts everything, and its lineage: the bodies each was given.
#[derive(Default)]
struct Chat {
    forwarded: Rc<Forwarded>,
    merged: RefCell<Vec<Value>>,
}
#[derive(Default)]
struct Forwarded(RefCell<Vec<Value>>);
#[async_trait(?Send)]
impl HostClient for Forwarded {
    async fn open(&self, _method: &str, _path: &str, _init: HostOpenInit) -> Result<HostStream> {
        unasked()
    }
    async fn json(&self, _method: &str, _path: &str, body: Option<Value>, _init: HostJsonInit) -> Result<HostJsonResponse> {
        self.0.borrow_mut().push(body.unwrap_or_default());
        Ok(HostJsonResponse { status: 200, value: Some(json!({ "seq": 1 })), raw: r#"{"seq":1}"#.into() })
    }
}
#[async_trait(?Send)]
impl ChatUploads for Chat {
    async fn upload_attachment(self: Rc<Self>, _: &str, _: UploadAttachmentQuery, _: Readable) -> Result<UploadAttachmentResponse> {
        unasked()
    }
    async fn publish_html_render(self: Rc<Self>, _: PublishHtmlRenderInput) -> Result<HtmlRenderReference> {
        unasked()
    }
    async fn preview_html_render(self: Rc<Self>, _: HtmlPreviewRequest) -> Result<HtmlPreview> {
        unasked()
    }
}
fn s1() -> SessionSummary {
    SessionSummary { id: "s1".into(), ..chat_summary() }
}
#[async_trait(?Send)]
impl AgentChatRoutes for Chat {
    fn route_deps(self: Rc<Self>) -> Option<AgentChatRouteDeps> {
        Some(AgentChatRouteDeps { client: self.forwarded.clone(), chat_session: Rc::new(|_| Some(s1())), ..chat_route_deps() })
    }
    fn has_chat(&self, _id: &str) -> bool {
        true
    }
    fn chat_summary(&self, _id: &str) -> Option<SessionSummary> {
        Some(s1())
    }
}
#[async_trait(?Send)]
impl LineageRouteService for Chat {
    fn view(&self, _session_id: &str) -> Result<SessionLineageResponse> {
        unasked()
    }
    async fn merge_back(self: Rc<Self>, _child_id: &str, request: &Value) -> Result<MergeBackResponse> {
        self.merged.borrow_mut().push(request.clone());
        Ok(MergeBackResponse { parent_session_id: "p".into(), delivery: MergeBackDelivery::Queued, merge_id: "m".into(), seq: None })
    }
    async fn act_on_merge(self: Rc<Self>, _session_id: &str, _merge_id: &str, _request: &Value) -> Result<MergeBackActionResponse> {
        unasked()
    }
}

/// through createServer's real routes: the remote app strips trusted turn, merge-back and interrupt fields; the socket app keeps them
#[rt::test]
async fn the_remote_app_strips_trusted_turn_merge_back_and_interrupt_fields() {
    let auth = test_auth_sessions().await;
    let caused_by = json!({ "threadId": "a", "exchangeId": "x", "hop": 1 });
    let cause = json!({ "kind": "parent-stopped", "parentSessionId": "p", "parentTitle": "P", "action": "interrupted" });
    for mode in [ServerMode::Remote, ServerMode::Local] {
        let chat = Rc::new(Chat::default());
        let services = Services {
            sessions: Some(InertSessions::listing(vec![s1()])),
            agent_chat: Some(chat.clone()),
            lineage: Some(chat.clone()),
            ..Default::default()
        };
        let (app, _) = daemon_app(&auth, mode, services);
        let post = async |url: &str, payload: Value| -> InjectResponse {
            app.inject(signed(Inject::post(url).json(&payload), &auth, mode)).await.unwrap()
        };
        let turn = json!({ "commandId": "c", "input": "hi", "causedBy": caused_by });
        let merge = json!({ "text": "r", "causedBy": caused_by });
        let interrupt = json!({ "commandId": "i", "cause": cause, "cascade": false });
        for (url, payload) in
            [("/api/sessions/s1/turn", &turn), ("/api/sessions/s1/merge-back", &merge), ("/api/sessions/s1/interrupt", &interrupt)]
        {
            let res = post(url, payload.clone()).await;
            assert_eq!(res.status_code, 200, "{url}: {}", res.body());
        }
        let (forwarded, merged) = (chat.forwarded.0.borrow().clone(), chat.merged.borrow().clone());
        if mode == ServerMode::Remote {
            assert_eq!(forwarded, [json!({ "commandId": "c", "input": "hi" }), json!({ "commandId": "i" })]);
            assert_eq!(merged, [json!({ "text": "r" })]);
        } else {
            assert_eq!(forwarded, [turn, interrupt], "socket-trusted on the socket app");
            assert_eq!(merged, [merge]);
        }
        app.close().await.unwrap();
    }
}
