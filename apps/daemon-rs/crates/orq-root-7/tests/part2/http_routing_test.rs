//! Port of apps/daemon/src/http-routing.test.ts
//!
//! The daemon's own router (`create_server`), driven through `inject` only:
//!
//! - the remote HTTP transport's bearer hook gates every `/api`, `/events` and `/mcp` route whatever spelling of the path reaches the router:
//!   the router percent-decodes a path before matching it, so the hook must not decide on the raw request line alone (`/%61pi/...` is routed
//!   to `/api/...`);
//! - a route parameter as long as the agent profile's item ids still matches its route;
//! - the embeddable chat's public `/embed/` files load from any origin without a bearer, cached by name, and a stale one is a JSON 404 rather
//!   than the SPA;
//! - a page loaded before a release switch still gets its hashed assets from the previous release's build, and nothing else comes from there.
use crate::support::{LOCAL, NoAccounts, NoProfiles, REMOTE, body, call, chat_route_deps, server, session, unasked};
use async_trait::async_trait;
use fastify::{Fastify, Inject, InjectResponse};
use orq_agent_chat_1::agent_chat::html_render_publish::PublishHtmlRenderInput;
use orq_agent_chat_2::agent_chat::secret_requests::{SecretRequestRegistry, SecretRequestRegistryOptions};
use orq_agent_chat_3::agent_chat::proxy_routes::AgentChatRouteDeps;
use orq_agent_chat_5::agent_chat::service::UploadAttachmentQuery;
use orq_agent_profile_2::agent_profile::routes::{AgentProfilePreviewReads, AgentProfileRouteService};
use orq_agent_profile_2::agent_profile::service::ImportDetailOrder;
use orq_api_5::api_pkg::{
    AgentProfileAgentId, AgentProfileOverviewResponse, AgentProfileSnapshot, CreateSessionProfileRequest, HookView, MarketplacePluginEntry,
    ProfileConflictPolicy, ProfileCopyPreviewResponse, ProfileCopyableKind, ProfileImportDetailResponse, ProfileImportScanResponse,
    ProfileInstructionsResponse, ProfileItemDetail, ProfileItemDraft, ProfileItemFilesResponse, ProfileMutationResponse, ProfilePluginPreviewResponse,
    ProfileTakenNames, agent_profile_routes, knowledge_routes, session_profile_routes,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{HtmlRenderReference, agent_chat_routes};
use orq_auth_1::auth::testing::{TestAuthSessions, test_auth_sessions};
use orq_contracts_1::mcp::daemon_api_contract::{HtmlPreview, HtmlPreviewRequest, UploadAttachmentResponse};
use orq_knowledge_1::knowledge::service::{KnowledgeService, KnowledgeServiceOptions};
use orq_knowledge_1::knowledge::test_fakes::{FakeKnowledgePlugins, FakeRuntime, fake_embedders};
use orq_knowledge_linking_1::knowledge::linking::testing::FAKE_RUNTIME;
use orq_knowledge_search_3::knowledge::search::test_fakes::silent_logger;
use orq_mcp_6::mcp::daemon_api::ChatUploads;
use orq_root_3::broadcaster::Broadcaster;
use orq_root_7::daemon_index::{AgentChatRoutes, AgentProfiles, CreateServerOptions, Services};
use orq_session_profiles_1::session_profiles::store::{SessionProfileStore, SessionProfileStoreOptions};
use orq_session_profiles_3::session_profiles::service::{SessionProfileService, SessionProfileServiceOptions};
use rt::json::Value;
use rt::stream::Readable;
use rt::testing::{TempDir, temp_dir};
use rt::{Result, fs};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const ROOT: &str = "/nonexistent-orquester-auth-path-test";

fn web_app(serve_web: &str, web_fallback: Option<&str>) -> Fastify {
    let options = CreateServerOptions { serve_web: Some(serve_web.to_owned()), web_fallback: web_fallback.map(str::to_owned), ..REMOTE };
    server(ROOT, Services::default(), options)
}

/// The remote app over `services`, and a session token for it.
fn remote_app(auth: &TestAuthSessions, services: Services) -> Fastify {
    server(ROOT, Services { auth_sessions: Some(auth.auth_sessions.clone()), ..services }, REMOTE)
}

/// `app.inject({ method, url, headers: { authorization: BEARER } })`.
async fn signed_in(app: &Fastify, auth: &TestAuthSessions, method: &str, url: &str) -> InjectResponse {
    app.inject(Inject::new(method, url).header("authorization", auth.bearer.as_str())).await.unwrap()
}

/// Each CLI's own config as far as these tests read it.
#[derive(Default)]
struct AgentConfig {
    overviews: Cell<u32>,
    /// The item ids asked for.
    seen: RefCell<Vec<String>>,
}
impl AgentProfiles for AgentConfig {}
#[async_trait(?Send)]
impl AgentProfileRouteService for AgentConfig {
    async fn overview(&self) -> Result<AgentProfileOverviewResponse> {
        self.overviews.set(self.overviews.get() + 1);
        Ok(AgentProfileOverviewResponse::default())
    }
    async fn read_item(&self, _: AgentProfileAgentId, id: &str) -> Result<ProfileItemDetail> {
        self.seen.borrow_mut().push(id.to_owned());
        let hook = HookView { event: "Stop".into(), command: "t".into(), ..Default::default() };
        Ok(ProfileItemDetail::Hook { item: Default::default(), hook })
    }
    async fn snapshot(&self, _: AgentProfileAgentId) -> Result<AgentProfileSnapshot> {
        unasked()
    }
    async fn create(&self, _: AgentProfileAgentId, _: ProfileItemDraft, _: ProfileConflictPolicy) -> Result<ProfileMutationResponse> {
        unasked()
    }
    async fn create_from_import(&self, _: AgentProfileAgentId, _: &str, _: &[String], _: ProfileConflictPolicy) -> Result<ProfileMutationResponse> {
        unasked()
    }
    async fn update(&self, _: AgentProfileAgentId, _: &str, _: &str, _: ProfileItemDraft) -> Result<ProfileMutationResponse> {
        unasked()
    }
    async fn set_enabled(&self, _: AgentProfileAgentId, _: &str, _: &str, _: bool) -> Result<ProfileMutationResponse> {
        unasked()
    }
    async fn remove(&self, _: AgentProfileAgentId, _: &str, _: &str) -> Result<ProfileMutationResponse> {
        unasked()
    }
    async fn trust(&self, _: AgentProfileAgentId, _: &str, _: &str) -> Result<ProfileMutationResponse> {
        unasked()
    }
    async fn copy(&self, _: AgentProfileAgentId, _: &str, _: AgentProfileAgentId, _: ProfileConflictPolicy) -> Result<ProfileMutationResponse> {
        unasked()
    }
    async fn read_instructions(&self, _: AgentProfileAgentId) -> Result<ProfileInstructionsResponse> {
        unasked()
    }
    async fn write_instructions(&self, _: AgentProfileAgentId, _: &str, _: &str) -> Result<ProfileMutationResponse> {
        unasked()
    }
    async fn migrate_legacy_instructions(&self, _: AgentProfileAgentId, _: &str) -> Result<ProfileMutationResponse> {
        unasked()
    }
    async fn scan_git(&self, _: AgentProfileAgentId, _: &str) -> Result<ProfileImportScanResponse> {
        unasked()
    }
    async fn scan_upload(&self, _: AgentProfileAgentId, _: &str, _: &str) -> Result<ProfileImportScanResponse> {
        unasked()
    }
    fn assert_can_scan_upload(&self, _: AgentProfileAgentId) -> Result<()> {
        unasked()
    }
    async fn list_marketplace_plugins(&self, _: AgentProfileAgentId, _: &str) -> Result<Vec<MarketplacePluginEntry>> {
        unasked()
    }
}
#[async_trait(?Send)]
impl AgentProfilePreviewReads for AgentConfig {
    async fn item_files(&self, _: AgentProfileAgentId, _: &str) -> Result<ProfileItemFilesResponse> {
        unasked()
    }
    async fn import_detail(
        &self,
        _: AgentProfileAgentId,
        _: &str,
        _: ProfileConflictPolicy,
        _: ImportDetailOrder,
    ) -> Result<ProfileImportDetailResponse> {
        unasked()
    }
    async fn plugin_preview(&self, _: AgentProfileAgentId, _: &str, _: &str) -> Result<ProfilePluginPreviewResponse> {
        unasked()
    }
    async fn keep_both_name(&self, _: AgentProfileAgentId, _: ProfileCopyableKind, _: &str, _: Option<&ProfileTakenNames>) -> Result<String> {
        unasked()
    }
    async fn copy_preview(
        &self,
        _: AgentProfileAgentId,
        _: &str,
        _: AgentProfileAgentId,
        _: ProfileConflictPolicy,
        _: Option<&ProfileTakenNames>,
    ) -> Result<ProfileCopyPreviewResponse> {
        unasked()
    }
}

/// the bearer hook refuses percent-encoded spellings of a gated path
#[rt::test]
async fn the_bearer_hook_refuses_percent_encoded_spellings_of_a_gated_path() {
    let auth = test_auth_sessions().await;
    let config = Rc::new(AgentConfig::default());
    let app = remote_app(&auth, Services { agent_profile: Some(config.clone()), ..Services::default() });
    let spellings = [
        "/api/agent-profile",
        "/%61pi/agent-profile",
        "/%61%70%69/agent-profile",
        "/%41pi/agent-profile",
        "/api/agent-profil%65",
        "/%65vents",
        "/%6dcp",
    ];
    for url in spellings {
        let status = call(&app, "GET", url).await.status_code;
        assert!(status == 401 || status == 404, "{url} answered {status}");
    }
    assert_eq!(config.overviews.get(), 0);
    assert_eq!(signed_in(&app, &auth, "GET", "/%61pi/agent-profile").await.status_code, 200);
    assert_eq!(config.overviews.get(), 1);
    // The public auth-info endpoint stays public.
    assert_eq!(call(&app, "GET", "/api/auth/info").await.status_code, 200);
    app.close().await.unwrap();
}

/// the Agent Profiles routes are on both transports, bearer-gated on the remote one
#[rt::test]
async fn the_agent_profiles_routes_are_on_both_transports_bearer_gated_on_the_remote_one() {
    let auth = test_auth_sessions().await;
    let appdir = temp_dir("orq-session-profiles-");
    // One profile: listing it reads its preparation state once.
    let reads = Rc::new(Cell::new(0));
    let counted = reads.clone();
    let store = SessionProfileStore::new(SessionProfileStoreOptions { appdir: appdir.path().to_owned(), now: None, new_id: None });
    let profiles = SessionProfileService::new(SessionProfileServiceOptions {
        prepare_status: Some(Rc::new(move |_| {
            counted.set(counted.get() + 1);
            Vec::new()
        })),
        ..SessionProfileServiceOptions::new(store)
    });
    profiles.init().await.unwrap();
    profiles.create(CreateSessionProfileRequest { name: "SEO".into(), ..Default::default() }).await.unwrap();
    reads.set(0);
    let services = || Services { session_profiles: Some(profiles.clone()), ..Services::default() };
    let remote = remote_app(&auth, services());
    let local = server(ROOT, services(), LOCAL);
    for url in [session_profile_routes::LIST, "/%61pi/session-profiles", &session_profile_routes::profile("p1")] {
        assert_eq!(call(&remote, "GET", url).await.status_code, 401, "{url}");
    }
    assert_eq!(reads.get(), 0);
    let authorized = signed_in(&remote, &auth, "GET", session_profile_routes::LIST).await;
    assert_eq!(authorized.status_code, 200, "{}", authorized.body());
    // The unix socket is trusted local control: no bearer.
    let socket = call(&local, "GET", session_profile_routes::LIST).await;
    assert_eq!(socket.status_code, 200, "{}", socket.body());
    assert_eq!(reads.get(), 2);
    remote.close().await.unwrap();
    local.close().await.unwrap();
}

/// agent profile item routes match ids longer than the router's default 100-character parameter
#[rt::test]
async fn agent_profile_item_routes_match_ids_longer_than_the_routers_default_parameter() {
    let auth = test_auth_sessions().await;
    let config = Rc::new(AgentConfig::default());
    let app = remote_app(&auth, Services { agent_profile: Some(config.clone()), ..Services::default() });
    let id = format!("command:{}/{}", "a".repeat(64), "b".repeat(64));
    let res = signed_in(&app, &auth, "GET", &agent_profile_routes::item(AgentProfileAgentId::Claude, &id)).await;
    assert_eq!(res.status_code, 200, "{}", res.body());
    assert_eq!(*config.seen.borrow(), [id]);
    app.close().await.unwrap();
}

/// A healthy host with the one chat `t1`, whose attachments are all gone; the ones asked for, and the bearers the socket's callers sent.
#[derive(Default)]
struct OneChat {
    resolved: Rc<RefCell<Vec<String>>>,
    seen: RefCell<Vec<Option<String>>>,
}
#[async_trait(?Send)]
impl ChatUploads for OneChat {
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
#[async_trait(?Send)]
impl AgentChatRoutes for OneChat {
    fn route_deps(self: Rc<Self>) -> Option<AgentChatRouteDeps> {
        let resolved = self.resolved.clone();
        Some(AgentChatRouteDeps {
            chat_session: Rc::new(|id| (id == "t1").then(|| session(json!({ "id": id, "kind": "agent-chat" })))),
            attachment_path: Rc::new(move |_, attachment_id| {
                resolved.borrow_mut().push(attachment_id.to_owned());
                Box::pin(async { Ok(None) })
            }),
            ..chat_route_deps()
        })
    }
    fn protected_pids(&self) -> Result<Vec<i64>> {
        Ok(Vec::new())
    }
    fn authorize_host_request(&self, authorization: Option<&str>) -> bool {
        self.seen.borrow_mut().push(authorization.map(str::to_owned));
        authorization == Some("Bearer host-token")
    }
}

/// an agent page's signed route passes the bearer hook on its signature alone; minting still needs the bearer
#[rt::test]
async fn an_agent_pages_signed_route_passes_the_bearer_hook_on_its_signature_alone() {
    let page = "t1-0f8fad5b-d9cb-469f-a165-70867728950e-html";
    let auth = test_auth_sessions().await;
    let chat = Rc::new(OneChat::default());
    let app = remote_app(&auth, Services { agent_chat: Some(chat.clone()), ..Services::default() });
    let status = async |method: &str, url: &str| call(&app, method, url).await.status_code;
    // Minting is an ordinary chat route: the bearer gates it.
    let mint = agent_chat_routes::visual_url("t1", page);
    assert_eq!(status("POST", &mint).await, 401);
    let minted = signed_in(&app, &auth, "POST", &mint).await;
    assert_eq!(minted.status_code, 200, "{}", minted.body());
    let path = body(&minted)["path"].as_str().unwrap().to_owned();
    // The frame's request carries no bearer: the signature authorises it.
    assert_eq!(status("GET", &path).await, 404, "past the hook, to a gone file");
    assert_eq!(*chat.resolved.borrow(), [page]);
    // Without a valid signature the route itself refuses.
    assert_eq!(status("GET", &agent_chat_routes::visual("t1", page)).await, 403);
    // The bare prefix is no page route: gated like any other /api path.
    assert_eq!(status("GET", "/api/agent-visuals").await, 401);
    // Percent-encoded spellings: the router decodes them onto the page route, whose own signature check still refuses an unsigned request,
    // and with a valid signature they reach the same handler, never a gated one.
    assert_eq!(status("GET", &format!("/api/agent%2Dvisuals/t1/{page}")).await, 403);
    assert_eq!(status("GET", &format!("/%61pi/agent-visuals/t1/{page}")).await, 403);
    let encoded_signed = path.replace("/api/agent-visuals/", "/api/agent%2Dvisuals/");
    assert_eq!(status("GET", &encoded_signed).await, 404, "past the hook, to a gone file");
    // An encoded traversal stays a page-route parameter, refused by the signature.
    let traversals = [
        "/api/agent-visuals/t1/..%2F..%2Fsessions".to_owned(),
        "/api/agent-visuals/..%2Fsessions/x".to_owned(),
        format!("/api/agent-visuals/t1/{page}%2F..%2F..%2F..%2Fagent-profile"),
    ];
    for url in traversals {
        let status = status("GET", &url).await;
        assert!([403, 404, 401].contains(&status), "{url} answered {status}");
    }
    // The mint route stays gated in any spelling.
    assert_eq!(status("POST", &format!("/%61pi/sessions/t1/visuals/{page}/url")).await, 401);
    assert_eq!(*chat.resolved.borrow(), [page, page], "only signed requests ever reached the host");
    app.close().await.unwrap();
}

/// the session-tool call route is socket-only, and the socket still requires the agent host's bearer
#[rt::test]
async fn the_session_tool_call_route_is_socket_only_and_requires_the_agent_hosts_bearer() {
    let route = "/api/agent-host/session-tools/call";
    let body = json!({ "threadId": "t", "callId": "c", "name": "echo", "arguments": {} });
    // Remote HTTP: not mounted at all, even for an authenticated caller.
    let auth = test_auth_sessions().await;
    let app = remote_app(&auth, Services::default());
    let res = app.inject(Inject::post(route).header("authorization", auth.bearer.as_str()).json(&body)).await.unwrap();
    assert_eq!(res.status_code, 404);
    app.close().await.unwrap();
    // The unix socket: mounted, but only the host's own token passes.
    let chat = Rc::new(OneChat::default());
    let services = Services { agent_chat: Some(chat.clone()), ..Services::default() };
    let local = server(ROOT, services, LOCAL);
    let anonymous = local.inject(Inject::post(route).json(&body)).await.unwrap();
    assert_eq!(anonymous.status_code, 401);
    let host = local.inject(Inject::post(route).header("authorization", "Bearer host-token").json(&body)).await.unwrap();
    assert_eq!(host.status_code, 404, "past the gate: the thread is unknown");
    assert_eq!(*chat.seen.borrow(), [None, Some("Bearer host-token".to_owned())]);
    local.close().await.unwrap();
}

/// the request_secret routes are mounted on remote HTTP behind its bearer, never echoing an answer
#[rt::test]
async fn the_request_secret_routes_are_mounted_on_remote_http_behind_its_bearer() {
    let auth = test_auth_sessions().await;
    let services = Services {
        secret_requests: Some(SecretRequestRegistry::new(SecretRequestRegistryOptions::new(|_| {}))),
        agent_chat: Some(Rc::new(OneChat::default())),
        ..Services::default()
    };
    let app = remote_app(&auth, services);
    let list = "/api/sessions/t1/secret-requests";
    let answer = Inject::post("/api/sessions/t1/secret-requests/r1").json(&json!({ "answer": "provide", "value": "never-echoed-value" }));
    assert_eq!(call(&app, "GET", list).await.status_code, 401);
    assert_eq!(app.inject(answer.clone()).await.unwrap().status_code, 401);
    assert_eq!(signed_in(&app, &auth, "GET", list).await.status_code, 200);
    let unknown = app.inject(answer.header("authorization", auth.bearer.as_str())).await.unwrap();
    assert_eq!(unknown.status_code, 404, "past the gate: no such request");
    assert!(!unknown.body().contains("never-echoed-value"));
    app.close().await.unwrap();
}

/// the Knowledge Graph routes are bearer-gated on the remote transport, worker routes absent there
#[rt::test]
async fn the_knowledge_graph_routes_are_bearer_gated_on_the_remote_transport() {
    let appdir = temp_dir("kg-http-");
    let runtime = FakeRuntime::new();
    runtime.set(Some(FAKE_RUNTIME.clone()));
    let knowledge = KnowledgeService::new(KnowledgeServiceOptions {
        tools_changed: Some(Rc::new(|| {})),
        runtime: Some(runtime),
        embedders: Some(fake_embedders().factory()),
        logger: Some(silent_logger()),
        ..KnowledgeServiceOptions::new(
            appdir.path(),
            FakeKnowledgePlugins::new(true),
            Rc::new(NoAccounts),
            Rc::new(|_| None),
            Rc::new(NoProfiles),
            Rc::new(Broadcaster::new()),
        )
    });
    knowledge.start().await;
    let auth = test_auth_sessions().await;
    let app = remote_app(&auth, Services { knowledge: Some(knowledge.clone()), ..Services::default() });
    let gated = [
        ("GET", knowledge_routes::STATUS, None),
        ("GET", knowledge_routes::SETTINGS, None),
        ("PUT", knowledge_routes::SETTINGS, Some(json!({ "concurrency": 2 }))),
        ("GET", knowledge_routes::COLLECTIONS, None),
        ("GET", knowledge_routes::ENTRIES, None),
        ("GET", knowledge_routes::GRAPH, None),
        ("POST", knowledge_routes::SEARCH, Some(json!({ "query": "seo" }))),
        ("POST", knowledge_routes::SAVE, Some(json!({ "entries": [] }))),
        ("POST", knowledge_routes::REBUILD, Some(json!({}))),
    ];
    let request = |method: &str, url: &str, payload: Option<&Value>| match payload {
        Some(payload) => Inject::new(method, url).json(payload),
        None => Inject::new(method, url),
    };
    for (method, url, payload) in &gated {
        let res = app.inject(request(method, url, payload.as_ref())).await.unwrap();
        assert_eq!(res.status_code, 401, "{method} {url} without a bearer");
    }
    for url in [knowledge_routes::STATUS, knowledge_routes::COLLECTIONS] {
        let res = signed_in(&app, &auth, "GET", url).await;
        assert_eq!(res.status_code, 200, "{}", res.body());
    }
    for url in [knowledge_routes::WORKER_NEXT, knowledge_routes::WORKER_SUBMIT] {
        let request = request("POST", url, Some(&json!({}))).header("authorization", auth.bearer.as_str());
        assert_eq!(app.inject(request).await.unwrap().status_code, 404, "{url} must not exist on the remote transport");
    }
    app.close().await.unwrap();
    knowledge.stop().await;
}

fn web_dir_with_embed() -> TempDir {
    let web = temp_dir("orq-web-");
    web.write("index.html", "<!doctype html><title>spa</title>");
    web.write("assets/app.1a2b3c4d.js", "export {};");
    web.write("embed/manifest.json", r#"{"contract":1,"entry":"agent-chat.3f9a2c1d.js"}"#);
    web.write("embed/agent-chat.3f9a2c1d.js", "export const contract = 1;");
    web.write("embed/chunks/katex.5e6f7a8b.js", "export {};");
    web
}

/// embed files load cross-origin without a bearer: hashed ones immutable, the manifest revalidated
#[rt::test]
async fn embed_files_load_cross_origin_without_a_bearer() {
    let web = web_dir_with_embed();
    let app = web_app(&web, None);
    for method in ["GET", "HEAD"] {
        for url in ["/embed/agent-chat.3f9a2c1d.js", "/embed/chunks/katex.5e6f7a8b.js"] {
            let res = call(&app, method, url).await;
            assert_eq!(res.status_code, 200, "{method} {url}");
            assert_eq!(res.header("access-control-allow-origin"), Some("*"));
            assert_eq!(res.header("cross-origin-resource-policy"), Some("cross-origin"));
            assert_eq!(res.header("cache-control"), Some("public, max-age=31536000, immutable"));
        }
    }
    let manifest = call(&app, "GET", "/embed/manifest.json").await;
    assert_eq!(manifest.status_code, 200);
    assert_eq!(manifest.json().unwrap()["entry"], "agent-chat.3f9a2c1d.js");
    assert_eq!(manifest.header("access-control-allow-origin"), Some("*"));
    assert_eq!(manifest.header("cache-control"), Some("no-cache"));

    let preflight = Inject::new("OPTIONS", "/embed/agent-chat.3f9a2c1d.js")
        .header("origin", "https://viewer.example")
        .header("access-control-request-method", "GET");
    let preflight = app.inject(preflight).await.unwrap();
    assert_eq!(preflight.status_code, 204);
    assert_eq!(preflight.header("access-control-allow-origin"), Some("*"));
    assert!(preflight.header("access-control-allow-methods").unwrap().contains("GET"));
    app.close().await.unwrap();
}

/// a missing embed file is a cross-origin JSON 404, not the SPA; other web paths keep their behaviour
#[rt::test]
async fn a_missing_embed_file_is_a_cross_origin_json_404_not_the_spa() {
    let web = web_dir_with_embed();
    let app = web_app(&web, None);
    for method in ["GET", "HEAD"] {
        let miss = call(&app, method, "/embed/agent-chat.deadbeef.js").await;
        assert_eq!(miss.status_code, 404, "{method}");
        assert!(miss.header("content-type").unwrap().contains("application/json"));
        assert_eq!(miss.header("access-control-allow-origin"), Some("*"));
        assert_eq!(miss.header("cross-origin-resource-policy"), Some("cross-origin"));
        assert!(!miss.header("cache-control").unwrap_or("").contains("immutable"));
    }
    assert_eq!(call(&app, "GET", "/embed/agent-chat.deadbeef.js").await.json().unwrap()["code"], "NOT_FOUND");

    let asset = call(&app, "GET", "/assets/app.1a2b3c4d.js").await;
    assert_eq!(asset.status_code, 200);
    assert_eq!(asset.header("access-control-allow-origin"), None);
    assert_eq!(asset.header("cross-origin-resource-policy"), None);
    assert_eq!(asset.header("cache-control"), Some("public, max-age=31536000, immutable"));
    for url in ["/workspace/project", "/embedded"] {
        let spa = call(&app, "GET", url).await;
        assert_eq!(spa.status_code, 200, "{url}");
        assert!(spa.body().contains("<title>spa</title>"));
        assert_eq!(spa.header("access-control-allow-origin"), None);
    }
    app.close().await.unwrap();
}

/// The previous release's build: its own index, service worker and chunks, one a symlink out of it.
async fn previous_web_dir() -> (TempDir, String) {
    let dir = temp_dir("orq-web-prev-");
    dir.write("index.html", "<!doctype html><title>previous</title>");
    dir.write("sw.js", "/* previous sw */");
    let secret = dir.write("secret.txt", "previous secret");
    dir.write("assets/Chat-Ab3_x9Zq.js", "export const previous = 1;");
    dir.write("assets/notes.txt", "previous notes");
    fs::symlink(&secret, &dir.join("assets/Leak-Zz9_8Yy7.js")).await.unwrap();
    dir.write("embed/chunks/mermaid.0a1b2c3d.js", "export const previous = 2;");
    dir.write("embed/manifest.json", r#"{"contract":1,"entry":"agent-chat.0a1b2c3d.js"}"#);
    let real = fs::realpath(&dir).await.unwrap();
    (dir, real)
}

/// a hashed asset the live build lacks comes from the previous build, with the live headers; nothing else does
#[rt::test]
async fn a_hashed_asset_the_live_build_lacks_comes_from_the_previous_build() {
    let live = web_dir_with_embed();
    let (_previous, previous) = previous_web_dir().await;
    let app = web_app(&live, Some(&previous));
    fs::unlink(&live.join("embed/manifest.json")).await.unwrap();

    let live_asset = call(&app, "GET", "/assets/app.1a2b3c4d.js").await;
    let chunk = call(&app, "GET", "/assets/Chat-Ab3_x9Zq.js").await;
    assert_eq!(chunk.status_code, 200);
    assert_eq!(chunk.body(), "export const previous = 1;");
    assert!(chunk.header("content-type").unwrap().contains("javascript"));
    assert_eq!(chunk.header("cache-control"), live_asset.header("cache-control"));

    let embed_chunk = call(&app, "GET", "/embed/chunks/mermaid.0a1b2c3d.js").await;
    assert_eq!(embed_chunk.status_code, 200);
    assert_eq!(embed_chunk.body(), "export const previous = 2;");
    assert_eq!(embed_chunk.header("cache-control"), Some("public, max-age=31536000, immutable"));
    assert_eq!(embed_chunk.header("access-control-allow-origin"), Some("*"));

    // The shell, the service worker and every unhashed file come from the live build or not at all.
    for url in ["/", "/index.html", "/sw.js", "/workspace/project"] {
        assert!(!call(&app, "GET", url).await.body().contains("previous"), "{url}");
    }
    for url in ["/embed/manifest.json", "/assets/notes.txt", "/assets/Leak-Zz9_8Yy7.js"] {
        let res = call(&app, "GET", url).await;
        assert_eq!(res.status_code, 404, "{url}");
        assert!(!res.body().contains("previous"), "{url}");
    }
    // Out of `assets/` by `..`: never the previous build's file (a path the router resolves to the root gets the SPA).
    for url in ["/assets/../secret.txt", "/assets/%2e%2e/secret.txt", "/assets/..%2fsecret.txt", "/assets/%2e%2e/%2e%2e/etc/passwd"] {
        let res = call(&app, "GET", url).await;
        assert!(!res.body().contains("previous") && !res.body().contains("root:"), "{url}");
    }
    app.close().await.unwrap();
}

/// without a previous build, a missing hashed asset is a JSON 404, not the SPA
#[rt::test]
async fn without_a_previous_build_a_missing_hashed_asset_is_a_json_404() {
    let web = web_dir_with_embed();
    let app = web_app(&web, None);
    for method in ["GET", "HEAD"] {
        let miss = call(&app, method, "/assets/Chat-Ab3_x9Zq.js").await;
        assert_eq!(miss.status_code, 404, "{method}");
        assert!(miss.header("content-type").unwrap().contains("application/json"));
    }
    app.close().await.unwrap();
}
