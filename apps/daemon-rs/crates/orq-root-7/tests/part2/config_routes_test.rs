//! Port of apps/daemon/src/config-routes.test.ts
//!
//! The routes that save daemon.json, app.json and remotes.json.
use crate::support::{LOCAL, body, send, server};
use fastify::{Fastify, Inject};
use orq_root_7::daemon_index::Services;
use rt::fs::{MkdirOptions, sync};
use rt::json::{Value, parse};
use rt::testing::{TempDir, temp_dir};
use serde_json::json;

fn harness() -> (TempDir, Fastify) {
    let root = temp_dir("orquester-config-routes-");
    let app = server(root.path(), Services::default(), LOCAL);
    (root, app)
}

fn home_server() -> Value {
    json!({ "id": "r1", "name": "Home", "kind": "remote", "baseUrl": "https://home.example" })
}

/// two saves of the app settings at once both land
#[rt::test]
async fn two_saves_of_the_app_settings_at_once_both_land() {
    let (root, app) = harness();
    futures::join!(
        send(&app, "PUT", "/api/config/app", json!({ "agents": { "claudeTimeoutMinutes": 20 } })),
        send(&app, "PUT", "/api/config/app", json!({ "usage": { "enabled": false } })),
    );
    let saved = parse(&sync::read_file_to_string(&root.join("app.json")).unwrap()).unwrap();
    assert_eq!((&saved["agents"]["claudeTimeoutMinutes"], &saved["usage"]["enabled"]), (&json!(20), &json!(false)));
    app.close().await.unwrap();
}

/// settings the disk refuses are a server error with its reason, not an invalid config
#[rt::test]
async fn settings_the_disk_refuses_are_a_server_error_with_its_reason() {
    let (root, app) = harness();
    // A directory at the file's name: the rename onto it fails.
    for file in ["app.json", "remotes.json"] {
        sync::mkdir(&root.join(file), MkdirOptions::RECURSIVE).unwrap();
    }
    for (url, payload) in [("/api/config/app", json!({ "agents": {} })), ("/api/config/remotes", json!([home_server()]))] {
        let answer = send(&app, "PUT", url, payload).await;
        assert_eq!(answer.status_code, 500, "{url}");
        assert!(body(&answer)["message"].as_str().unwrap().contains("EISDIR"), "{url}");
    }
    let invalid = send(&app, "PUT", "/api/config/app", json!({ "agents": "all" })).await;
    assert_eq!((invalid.status_code, &body(&invalid)["code"]), (400, &json!("INVALID_CONFIG")));
    app.close().await.unwrap();
}

/// a remotes save that is no list is refused and keeps the saved servers
#[rt::test]
async fn a_remotes_save_that_is_no_list_is_refused_and_keeps_the_saved_servers() {
    let (root, app) = harness();
    assert_eq!(send(&app, "PUT", "/api/config/remotes", json!([home_server()])).await.status_code, 200);
    let read = || sync::read_file_to_string(&root.join("remotes.json")).unwrap();
    let saved = read();
    let put = || Inject::put("/api/config/remotes");
    for request in [put().json(&json!({ "remotes": [home_server()] })), put()] {
        let refused = app.inject(request).await.unwrap();
        assert_eq!((refused.status_code, &body(&refused)["code"]), (400, &json!("INVALID_CONFIG")));
    }
    assert_eq!(read(), saved);
    app.close().await.unwrap();
}

/// an HTTP password shorter than 8 characters is refused and nothing is saved
#[rt::test]
async fn an_http_password_shorter_than_8_characters_is_refused_and_nothing_is_saved() {
    let (root, app) = harness();
    let change = json!({ "transports": { "http": { "enabled": true, "password": "1234567" } } });
    let refused = send(&app, "PUT", "/api/config/daemon", change).await;
    assert_eq!(body(&refused), json!({ "code": "INVALID_CONFIG", "message": "The password needs at least 8 characters." }));
    assert_eq!(refused.status_code, 400);
    assert!(!sync::exists(&root.join("daemon.json")));
    app.close().await.unwrap();
}
