//! Port of apps/daemon/src/http-routing.test.ts
//!
//! The daemon's own router (`create_server`), driven through `inject` only: the embeddable chat's public `/embed/` files load from any
//! origin without a bearer, cached by name, and a stale one is a JSON 404 rather than the SPA; a page loaded before a release switch still
//! gets its hashed assets from the previous release's build, and nothing else comes from there.
use super::testing::{remote, test_server};
use super::{AgentChatRoutes, CreateServerOptions, ServerMode, Services};
use async_trait::async_trait;
use fastify::{Fastify, Inject, InjectResponse};
use orq_agent_chat_1::agent_chat::html_render_publish::PublishHtmlRenderInput;
use orq_agent_chat_5::agent_chat::service::UploadAttachmentQuery;
use orq_api_agent_chat_13::api_pkg::agent_chat::HtmlRenderReference;
use orq_auth_1::auth::testing::test_auth_sessions;
use orq_contracts_1::mcp::daemon_api_contract::{HtmlPreview, HtmlPreviewRequest, UploadAttachmentResponse};
use orq_mcp_6::mcp::daemon_api::ChatUploads;
use rt::stream::Readable;
use rt::testing::{TempDir, temp_dir};
use rt::{Result, fs};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

const ROOT: &str = "/nonexistent-orquester-auth-path-test";

fn web_app(serve_web: &str, web_fallback: Option<&str>) -> Fastify {
    let options = CreateServerOptions { serve_web: Some(serve_web.to_owned()), web_fallback: web_fallback.map(str::to_owned), ..remote() };
    test_server(ROOT, Services::default(), options)
}

async fn call(app: &Fastify, method: &str, url: &str) -> InjectResponse {
    app.inject(Inject::new(method, url)).await.unwrap()
}

/// The agent chat as far as the socket-only routes need it.
#[derive(Default)]
struct HostBearer {
    seen: RefCell<Vec<Option<String>>>,
}
#[async_trait(?Send)]
impl ChatUploads for HostBearer {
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
impl AgentChatRoutes for HostBearer {
    fn authorize_host_request(&self, authorization: Option<&str>) -> bool {
        self.seen.borrow_mut().push(authorization.map(str::to_owned));
        authorization == Some("Bearer host-token")
    }
}

/// the session-tool call route is socket-only, and the socket still requires the agent host's bearer
#[rt::test]
async fn the_session_tool_call_route_is_socket_only_and_requires_the_agent_hosts_bearer() {
    let route = "/api/agent-host/session-tools/call";
    let body = json!({ "threadId": "t", "callId": "c", "name": "echo", "arguments": {} });
    // Remote HTTP: not mounted at all, even for an authenticated caller.
    let auth = test_auth_sessions().await;
    let app = test_server(ROOT, Services { auth_sessions: Some(auth.auth_sessions.clone()), ..Services::default() }, remote());
    let res = app.inject(Inject::post(route).header("authorization", auth.bearer.as_str()).json(&body)).await.unwrap();
    assert_eq!(res.status_code, 404);
    app.close().await.unwrap();
    // The unix socket: mounted, but only the host's own token passes.
    let chat = Rc::new(HostBearer::default());
    let services = Services { agent_chat: Some(chat.clone()), ..Services::default() };
    let local = test_server(ROOT, services, CreateServerOptions::new(false, ServerMode::Local));
    let anonymous = local.inject(Inject::post(route).json(&body)).await.unwrap();
    assert_eq!(anonymous.status_code, 401);
    let host = local.inject(Inject::post(route).header("authorization", "Bearer host-token").json(&body)).await.unwrap();
    assert_eq!(host.status_code, 404, "past the gate: the thread is unknown");
    assert_eq!(*chat.seen.borrow(), [None, Some("Bearer host-token".to_owned())]);
    local.close().await.unwrap();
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
    assert!(!asset.header("cache-control").unwrap_or("undefined").contains("immutable"));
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
