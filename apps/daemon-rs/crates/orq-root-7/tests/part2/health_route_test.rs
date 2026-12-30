//! Port of apps/daemon/src/health-route.test.ts
//!
//! `/health` and `/api/info` on the remote transport: liveness stays public and names only the service and the wire protocol; the daemon's
//! build stays behind authentication. Info also names the build of the web app the transport serves, read from that dist's `build-id`.
use crate::support::{REMOTE, server};
use fastify::{Fastify, Inject};
use orq_api_5::api_pkg::{ORQUESTER_PROTOCOL_VERSION, ORQUESTER_SERVICE};
use orq_auth_1::auth::testing::{TestAuthSessions, test_auth_sessions};
use orq_root_3::broadcaster::Broadcaster;
use orq_root_5::build_info::BuildInfo;
use orq_root_7::daemon_index::{CreateServerOptions, Services};
use rt::json::Value;
use rt::testing::temp_dir;
use serde_json::json;
use std::rc::Rc;

fn services(auth: &TestAuthSessions) -> Services {
    let build_info = BuildInfo { version: Some("1.2.3".into()), commit: Some("0123456789abcdef0123456789abcdef01234567".into()) };
    Services {
        broadcaster: Some(Rc::new(Broadcaster::new())),
        build_info: Some(build_info),
        auth_sessions: Some(auth.auth_sessions.clone()),
        ..Services::default()
    }
}

async fn info(app: &Fastify, bearer: &str) -> Value {
    app.inject(Inject::get("/api/info").header("authorization", bearer)).await.unwrap().json().unwrap()
}

/// health is public and identifies the service; info carries the build to signed-in clients
#[rt::test]
async fn health_is_public_and_info_carries_the_build_to_signed_in_clients() {
    let root = temp_dir("orq-health-route-");
    let auth = test_auth_sessions().await;
    let app = server(&root, services(&auth), REMOTE);

    let health = app.inject(Inject::get("/health")).await.unwrap();
    assert_eq!(health.status_code, 200);
    assert_eq!(health.json().unwrap(), json!({ "ok": true, "service": ORQUESTER_SERVICE, "protocol": ORQUESTER_PROTOCOL_VERSION }));

    assert_eq!(app.inject(Inject::get("/api/info")).await.unwrap().status_code, 401);
    let info = app.inject(Inject::get("/api/info").header("authorization", auth.bearer.as_str())).await.unwrap();
    assert_eq!(info.status_code, 200);
    let body = info.json().unwrap();
    assert_eq!(body["protocol"], json!(ORQUESTER_PROTOCOL_VERSION));
    assert_eq!(body["build"], "0123456789ab");
    assert_eq!(body["version"], "1.2.3");
    assert_eq!(body["events"]["seq"], 0);
    assert_eq!(body["commit"], "0123456789abcdef0123456789abcdef01234567");
    app.close().await.unwrap();
}

/// info reports the build-id of the web dist the transport serves, not the daemon's commit
#[rt::test]
async fn info_reports_the_build_id_of_the_web_dist_the_transport_serves() {
    let root = temp_dir("orq-health-web-");
    root.write("index.html", "<!doctype html><title>spa</title>");
    root.write("build-id", "0a1b2c3\n");
    let auth = test_auth_sessions().await;
    let web = server(&root, services(&auth), CreateServerOptions { serve_web: Some(root.path().to_owned()), ..REMOTE });
    let bare = server(&root, services(&auth), REMOTE);

    let first = info(&web, &auth.bearer).await;
    assert_eq!(first["build"], "0123456789ab");
    assert_eq!(first["webBuild"], "0a1b2c3");
    // A dev checkout rebuilds its dist under the running daemon.
    root.write("build-id", "def5678\n");
    assert_eq!(info(&web, &auth.bearer).await["webBuild"], "def5678");
    assert_eq!(info(&bare, &auth.bearer).await["webBuild"], Value::Null, "a transport that serves no web app");
    web.close().await.unwrap();
    bare.close().await.unwrap();
}
