//! apps/daemon/src/chat-client/index.ts has no test of its own; this holds what its comments promise.
use super::*;
use fastify::{Fastify, FastifyOptions};
use orq_mcp_6::mcp::daemon_api::{DaemonMethod, LivePath};
use orq_root_3::broadcaster::Broadcaster;
use serde_json::json;
use std::cell::RefCell;

/// The daemon's client of itself carries no bearer, and its two roots follow `PUT /api/config/daemon`.
#[rt::test]
async fn the_internal_client_sends_no_authorization_and_follows_both_roots() {
    let app = Fastify::new(FastifyOptions::default());
    app.get("/api/echo", |req, _| async move { Ok(json!({ "auth": req.header("authorization"), "accept": req.header("accept") })) });
    let (root, dir) = (Rc::new(RefCell::new("/root-a".to_owned())), Rc::new(RefCell::new("/dir-a".to_owned())));
    let (live_root, live_dir) = (root.clone(), dir.clone());
    let api = create_internal_daemon_api(InternalDaemonApiOptions::new(
        &app,
        Rc::new(Broadcaster::new()),
        LivePath::live(move || live_root.borrow().clone()),
        LivePath::live(move || live_dir.borrow().clone()),
    ));

    let answer = api.request(DaemonMethod::Get, "/api/echo", Default::default()).await.unwrap();
    assert_eq!((answer.status, answer.body), (200, json!({ "auth": null, "accept": "application/json" })));

    assert_eq!((api.fs_root(), api.workspaces_dir()), ("/root-a".to_owned(), "/dir-a".to_owned()));
    *root.borrow_mut() = "/root-b".into();
    *dir.borrow_mut() = "/dir-b".into();
    assert_eq!((api.fs_root(), api.workspaces_dir()), ("/root-b".to_owned(), "/dir-b".to_owned()));
    app.close().await.unwrap();
}
