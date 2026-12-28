//! Port of apps/daemon/src/secret-files/routes.test.ts
//!
//! Route-level coverage for /api/secret-files: statuses, the `{ code, message }` envelope, the plugin gate, the principal, the bearer on the
//! remote transport, and no secret in any body. Inject only: nothing listens; the service runs over the in-memory fakes.
use crate::support::{LOCAL, REMOTE, Root, body, list, server, text_of, with};
use fastify::{Fastify, FastifyOptions, Inject, InjectResponse};
use orq_api_5::api_pkg::secret_files_routes as routes;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentPrincipal, CallerPrincipal, PRINCIPAL_TOKEN_HEADER};
use orq_auth_1::auth::testing::{TestAuthSessions, test_auth_sessions};
use orq_mcp_6::mcp::principal::mint_principal_token;
use orq_root_7::daemon_index::{CreateServerOptions, Services};
use orq_secret_files_2::secret_files::routes::{SecretFilesRoutesDeps, register_secret_files_routes};
use orq_secret_files_2::secret_files::test_fakes::{FakePutOptions, Harness, HarnessCloneOptions, HarnessOptions, REPO, WS, make_harness, root_in};
use rt::Error;
use rt::console::Logger;
use rt::json::{Value, stringify, to_value};
use rt::uri::encode_uri_component;
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

/// Every line logged.
#[derive(Default)]
struct Lines(RefCell<Vec<String>>);
impl Logger for Lines {
    fn warn(&self, line: &str) {
        self.0.borrow_mut().push(line.into());
    }
    fn error(&self, line: &str) {
        self.0.borrow_mut().push(line.into());
    }
}

/// The routes alone, over one fake service.
struct App {
    h: Harness,
    logs: Rc<Lines>,
    app: Fastify,
}
impl App {
    async fn new() -> Self {
        Self::over(make_harness(HarnessOptions::default()).await)
    }
    fn over(h: Harness) -> Self {
        let (app, logs) = (Fastify::new(FastifyOptions::default()), Rc::new(Lines::default()));
        register_secret_files_routes(&app, SecretFilesRoutesDeps { service: h.service.clone(), logger: Some(logs.clone()) });
        Self { h, logs, app }
    }
    /// `?params` after `url`.
    async fn get(&self, url: &str, params: &[(&str, &str)]) -> InjectResponse {
        self.app.inject(Inject::get(query(url, params))).await.unwrap()
    }
    async fn send(&self, method: &str, url: &str, payload: Value) -> InjectResponse {
        self.app.inject(Inject::new(method, url).json(&payload)).await.unwrap()
    }
    async fn delete(&self) -> InjectResponse {
        self.app.inject(Inject::delete(query(routes::VAULT, &VAULT))).await.unwrap()
    }
    fn put(&self, path: &str, content: &str) {
        self.h.fs.put(path, content, FakePutOptions::default());
    }
    async fn close(self) {
        self.app.close().await.unwrap();
        self.h.service.stop();
    }
}

const VAULT: [(&str, &str); 2] = [("workspace", WS), ("repoKey", REPO)];

fn query(url: &str, params: &[(&str, &str)]) -> String {
    let params: Vec<String> = params.iter().map(|(name, value)| format!("{name}={}", encode_uri_component(value))).collect();
    format!("{url}?{}", params.join("&"))
}
/// [`VAULT`]'s query and `more`.
fn in_vault<'a>(more: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    [&VAULT, more].concat()
}
/// `{ workspace, repoKey, …fields }`.
fn of_vault(fields: Value) -> Value {
    with(json!({ "workspace": WS, "repoKey": REPO }), fields)
}
/// The setup of `.env`, its first version from `project`.
fn setup_env(project: &str) -> Value {
    of_vault(json!({ "files": [{ "path": ".env", "source": { "projectPath": project } }], "excluded": [] }))
}
#[track_caller]
fn refused(response: &InjectResponse, status: i64, code: &str) {
    assert_eq!(response.status_code, status, "{}", response.body());
    assert_eq!(body(response)["code"], code);
    assert!(body(response)["message"].as_str().is_some_and(|message| !message.is_empty()));
}
#[track_caller]
fn vault_of(response: &InjectResponse) -> Value {
    assert_eq!(response.status_code, 200, "{}", response.body());
    body(response)["vault"].clone()
}
fn clone(h: &Harness, name: &str) -> String {
    h.clone(name, HarnessCloneOptions::default())
}
/// Two clones with their own `.env`.
fn seed(h: &Harness) -> (String, String) {
    let (a, b) = (clone(h, "a"), clone(h, "b"));
    h.fs.put(&format!("{a}/.env"), "KEY=one\n", FakePutOptions::default());
    h.fs.put(&format!("{b}/.env"), "KEY=two\n", FakePutOptions::default());
    (a, b)
}
async fn set_up(h: &Harness, project: &str) {
    h.service.setup(&setup_env(project), Default::default()).await.unwrap();
}

/// setup, read, push, reset, compare and delete answer the contract's shapes
#[rt::test]
async fn setup_read_push_reset_compare_and_delete_answer_the_contracts_shapes() {
    let app = App::new().await;
    let (a, b) = seed(&app.h);
    let read = |project: &str| app.h.fs.read(&format!("{project}/.env"));

    let vault = vault_of(&app.send("POST", routes::SETUP, setup_env(&a)).await);
    assert_eq!(vault["workspace"], WS);
    assert_eq!(vault["files"][0]["updatedBy"], json!({ "kind": "user", "projectName": "a" }));
    let copy = list(&vault["clones"]).iter().find(|clone| clone["projectPath"] == b).expect("b's copy")["files"][0].clone();
    assert_eq!(copy["state"], "modified");

    let row = json!({
        "workspace": WS, "repoKey": REPO, "fileCount": 1, "clonesNeedingAttention": 1, "newCandidates": 0, "updatedAt": vault["updatedAt"]
    });
    assert_eq!(body(&app.get(routes::LIST, &[]).await)["vaults"], json!([row]));
    assert_eq!(vault_of(&app.get(routes::VAULT, &VAULT).await), vault);

    assert!(vault["revision"]["boot"].is_string());
    assert!(vault["revision"]["seq"].is_number());
    let compare = app.get(routes::COMPARE, &in_vault(&[("projectPath", &b), ("path", ".env")])).await;
    let token = text_of(&copy, "contentToken");
    assert!(!token.is_empty());
    let compared = json!({ "format": "env", "keys": [{ "key": "KEY", "change": "changed" }] });
    assert_eq!(body(&compare), json!({ "path": ".env", "contentToken": token, "compare": compared }));
    // A push whose `expect` no longer matches the copy: 409 CONTENT_CHANGED, nothing written.
    app.put(&format!("{b}/.env"), "KEY=two-edited\n");
    let push = of_vault(json!({ "projectPath": b }));
    let expecting = with(push.clone(), json!({ "expect": { ".env": token } }));
    refused(&app.send("POST", routes::PUSH, expecting).await, 409, "CONTENT_CHANGED");
    assert_eq!(read(&a).as_deref(), Some("KEY=one\n"));
    app.put(&format!("{b}/.env"), "KEY=two\n");

    assert_eq!(app.get(routes::CANDIDATES, &VAULT).await.status_code, 200);

    let files = app.send("PUT", routes::FILES, of_vault(json!({ "exclude": [".env.local"] }))).await;
    assert_eq!(vault_of(&files)["excluded"], json!([".env.local"]));

    vault_of(&app.send("POST", routes::PUSH, push.clone()).await);
    assert_eq!(read(&a).as_deref(), Some("KEY=two\n"));
    refused(&app.send("POST", routes::PUSH, push).await, 409, "NOTHING_TO_PUSH");

    app.put(&format!("{a}/.env"), "KEY=three\n");
    vault_of(&app.send("POST", routes::RESET, of_vault(json!({ "projectPath": a, "files": [".env"] }))).await);
    assert_eq!(read(&a).as_deref(), Some("KEY=two\n"));

    let deleted = app.delete().await;
    assert_eq!((deleted.status_code, deleted.body()), (204, ""));
    refused(&app.get(routes::VAULT, &VAULT).await, 404, "VAULT_NOT_FOUND");
    refused(&app.delete().await, 404, "VAULT_NOT_FOUND");
    app.close().await;
}

/// validation: workspace, repoKey, paths, clones and bodies are refused with their codes
#[rt::test]
async fn bad_workspaces_repo_keys_paths_clones_and_bodies_are_refused_with_their_codes() {
    let app = App::new().await;
    let (a, _) = seed(&app.h);
    set_up(&app.h, &a).await;

    refused(&app.get(routes::VAULT, &[("workspace", ".hidden"), ("repoKey", REPO)]).await, 400, "INVALID_REQUEST");
    refused(&app.get(routes::VAULT, &[("workspace", WS), ("repoKey", "/etc/passwd")]).await, 400, "INVALID_REQUEST");
    refused(&app.get(routes::VAULT, &[]).await, 400, "INVALID_REQUEST");
    refused(&app.get(routes::VAULT, &[("workspace", "nope"), ("repoKey", REPO)]).await, 404, "VAULT_NOT_FOUND");
    refused(&app.get(routes::CANDIDATES, &in_vault(&[("path", "a/../b")])).await, 400, "INVALID_PATH");
    refused(&app.get(routes::COMPARE, &in_vault(&[("projectPath", &a), ("path", ".git/config")])).await, 400, "INVALID_PATH");
    refused(&app.get(routes::COMPARE, &in_vault(&[("projectPath", &a), ("path", "x.env")])).await, 400, "FILE_NOT_MANAGED");
    for project in ["/ws/other/a", "/tmp", "", &root_in("a", "other")] {
        refused(&app.send("POST", routes::PUSH, of_vault(json!({ "projectPath": project }))).await, 400, "INVALID_CLONE");
    }
    let source = json!({ "projectPath": a });
    let bad = [
        ("POST", routes::PUSH, json!([1, 2]), "INVALID_REQUEST"),
        ("POST", routes::PUSH, of_vault(json!({ "projectPath": a, "files": ".env" })), "INVALID_REQUEST"),
        ("POST", routes::SETUP, of_vault(json!({ "files": [{ "path": "/abs", "source": source }] })), "INVALID_PATH"),
        ("POST", routes::SETUP, of_vault(json!({ "files": [{ "path": ".env.x" }] })), "INVALID_REQUEST"),
        ("POST", routes::SETUP, of_vault(json!({})), "INVALID_REQUEST"),
        ("PUT", routes::FILES, of_vault(json!({ "unmanage": ["x.env"] })), "FILE_NOT_MANAGED"),
    ];
    for (method, url, payload, code) in bad {
        refused(&app.send(method, url, payload).await, 400, code);
    }
    app.close().await;
}

/// plugin off: mutations 409 SECRET_FILES_DISABLED, reads 200; an unreadable store 503; other failures a fixed 500
#[rt::test]
async fn a_disabled_plugin_refuses_mutations_an_unreadable_store_is_503_and_other_failures_a_fixed_500() {
    let app = App::new().await;
    let (a, b) = seed(&app.h);
    set_up(&app.h, &a).await;
    app.h.plugin.set(false);
    app.h.settle().await;

    let push = of_vault(json!({ "projectPath": b }));
    let mutations = [
        app.send("POST", routes::SETUP, of_vault(json!({ "files": [], "excluded": [] }))).await,
        app.send("PUT", routes::FILES, of_vault(json!({ "exclude": [".env.local"] }))).await,
        app.send("POST", routes::PUSH, push.clone()).await,
        app.send("POST", routes::RESET, push.clone()).await,
        app.delete().await,
    ];
    for response in &mutations {
        refused(response, 409, "SECRET_FILES_DISABLED");
    }
    let of_copy = in_vault(&[("projectPath", &b), ("path", ".env")]);
    for (url, params) in [(routes::LIST, &[][..]), (routes::VAULT, &VAULT), (routes::CANDIDATES, &VAULT), (routes::COMPARE, &of_copy)] {
        assert_eq!(app.get(url, params).await.status_code, 200, "{url}");
    }

    app.h.plugin.set(true);
    app.h.settle().await;
    app.h.store.writable.set(false);
    refused(&app.send("POST", routes::PUSH, push).await, 503, "SECRET_FILES_UNAVAILABLE");
    app.h.store.writable.set(true);

    // A failure the service doesn't know: a fixed message, and only its kind is logged.
    let failing = HarnessOptions {
        overrides: Some(Box::new(|options| {
            options.list_projects = Rc::new(|| Box::pin(async { Err(Error::new("boom SUPERSECRET_IN_ERROR")) }));
        })),
        ..Default::default()
    };
    let broken = App::over(make_harness(failing).await);
    let response = broken.get(routes::CANDIDATES, &VAULT).await;
    refused(&response, 500, "SECRET_FILES_ERROR");
    let told = format!("{}{:?}{:?}", response.body(), broken.logs.0.borrow(), app.logs.0.borrow());
    assert!(!told.contains("SUPERSECRET"), "{told}");
    broken.close().await;
    app.close().await;
}

/// the daemon serves the routes on both transports with one service; the remote one requires the bearer
#[rt::test]
async fn both_transports_serve_one_service_and_the_remote_one_requires_the_bearer() {
    let h = make_harness(HarnessOptions::default()).await;
    let (a, b) = seed(&h);
    set_up(&h, &a).await;
    let root = Root::new("orquester-secret-files-server-", &[]);
    let TestAuthSessions { auth_sessions, bearer, .. } = test_auth_sessions().await;
    let build = |options: CreateServerOptions| {
        let services = Services { secret_files: Some(h.service.clone()), auth_sessions: Some(auth_sessions.clone()), ..Services::default() };
        server(&root.path, services, options)
    };
    let (local, remote) = (build(LOCAL), build(REMOTE));
    let vault = query(routes::VAULT, &VAULT);
    let push = of_vault(json!({ "projectPath": b }));

    assert_eq!(local.inject(routes::LIST).await.unwrap().status_code, 200);
    let token = bearer.strip_prefix("Bearer ").expect("a bearer");
    let unauthenticated = [
        Inject::get(routes::LIST),
        Inject::get(format!("{vault}&token={}", encode_uri_component(token))),
        Inject::post(routes::PUSH).json(&push),
    ];
    for request in unauthenticated {
        assert_eq!(remote.inject(request).await.unwrap().status_code, 401);
    }
    let authed = async || remote.inject(Inject::get(&vault).header("authorization", bearer.as_str())).await.unwrap();
    assert_eq!(authed().await.status_code, 200);

    // An in-chat agent's push (a server-stamped principal) is stamped with its thread.
    let agent = AgentPrincipal { thread_id: "thread-42".into(), project_path: b, ..Default::default() };
    let minted = mint_principal_token(&CallerPrincipal::Agent(agent));
    let request = Inject::post(routes::PUSH).header(PRINCIPAL_TOKEN_HEADER, minted.token.as_str()).json(&push);
    let pushed = vault_of(&local.inject(request).await.unwrap());
    minted.release();
    assert_eq!(pushed["files"][0]["updatedBy"], json!({ "kind": "agent", "threadId": "thread-42", "projectName": "b" }));
    // The same service answers on the other transport.
    assert_eq!(vault_of(&authed().await)["files"][0]["updatedBy"]["kind"], "agent");
    local.close().await.unwrap();
    remote.close().await.unwrap();
    h.service.stop();
}

/// no route body ever carries a secret value or content hash
#[rt::test]
async fn no_route_body_ever_carries_a_secret_value_or_content_hash() {
    let secret = "sk_live_SUPERSECRET_route_5xq";
    let app = App::new().await;
    let (a, b) = (clone(&app.h, "a"), clone(&app.h, "b"));
    app.put(&format!("{a}/.env"), &format!("TOKEN={secret}\nB=1\n"));
    app.put(&format!("{b}/.env"), &format!("TOKEN={secret}-b\n"));
    app.put(&format!("{a}/conf.txt"), &format!("password {secret}\n"));
    let merged = |path: &str| json!({ "path": path, "source": { "merge": true, "primary": a } });
    let conf = json!({ "path": "conf.txt", "source": { "projectPath": a } });
    let setup = |files: Value| of_vault(json!({ "files": files, "excluded": [] }));
    let responses = [
        app.get(routes::CANDIDATES, &VAULT).await,
        app.get(routes::CANDIDATES, &in_vault(&[("path", "conf.txt")])).await,
        app.send("POST", routes::SETUP, setup(json!([merged("conf.txt")]))).await,
        app.send("POST", routes::SETUP, setup(json!([merged(".env"), conf]))).await,
        app.get(routes::COMPARE, &in_vault(&[("projectPath", &b), ("path", ".env")])).await,
        app.get(routes::COMPARE, &in_vault(&[("projectPath", &b), ("path", "conf.txt")])).await,
        app.send("POST", routes::PUSH, of_vault(json!({ "projectPath": b }))).await,
        app.get(routes::LIST, &[]).await,
        app.get(routes::VAULT, &VAULT).await,
    ];
    let bodies: Vec<&str> = responses.iter().map(InjectResponse::body).collect();
    let everything = stringify(&json!({ "bodies": bodies, "events": to_value(&*app.h.events.borrow()), "logs": *app.logs.0.borrow() }));
    assert!(!everything.contains("SUPERSECRET"), "{everything}");
    let hashes: Vec<String> = app.h.store.blobs.borrow().keys().cloned().collect();
    assert!(!hashes.is_empty(), "the vault stored the files");
    for hash in &hashes {
        assert!(!everything.contains(hash), "a content hash leaked");
    }
    app.close().await;
}
