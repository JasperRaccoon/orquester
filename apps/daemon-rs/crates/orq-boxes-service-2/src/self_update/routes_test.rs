//! Port of apps/daemon/src/self-update/routes.test.ts
use super::super::service::SelfUpdateDeps;
use super::*;
use fastify::Inject;
use rt::Error;
use rt::fetch::{FetchFn, Response, fetch_fn};
use rt::testing::{TempDir, temp_dir};
use serde_json::{Value, json};
use std::cell::Cell;

struct Harness {
    app: Fastify,
    request_path: String,
    _dir: TempDir,
}

fn harness(can_update: bool, fetch: Option<FetchFn>) -> Harness {
    let dir = temp_dir("orq-self-update-routes-");
    dir.write(".git/config", "[remote \"origin\"]\n\turl = https://github.com/o/r.git\n");
    let request_path = dir.join("appdir/daemon/update-request");
    let service = SelfUpdateService::new(SelfUpdateDeps {
        repo_root: Some(dir.path().into()),
        commit: Some("a".repeat(40)),
        status_path: can_update.then(|| dir.join("status.json")),
        fetch: Some(fetch.unwrap_or_else(|| fetch_fn(|_, _| async { Err(Error::new("no network in route tests")) }))),
        ..SelfUpdateDeps::new(request_path.clone())
    });
    let app = Fastify::default();
    register_self_update_routes(&app, SelfUpdateRoutesDeps { service });
    Harness { app, request_path, _dir: dir }
}

fn is_iso_time(value: &Value) -> bool {
    value.as_str().is_some_and(|at| !rt::date::parse(at).is_nan())
}

/// GET answers the update status
#[rt::test]
async fn get_answers_the_status() {
    let h = harness(true, None);
    let response = h.app.inject(Inject::get(self_update_routes::STATUS)).await.unwrap();
    assert_eq!(response.status_code, 200);
    let expected = json!({
        "current": "a".repeat(40),
        "branch": "main",
        "repo": "o/r",
        "latest": null,
        "behindBy": 0,
        "checkedAt": null,
        "error": null,
        "canUpdate": true,
        "run": null,
        "requestStalled": false
    });
    assert_eq!(response.json().unwrap(), expected);
    h.app.close().await.unwrap();
}

/// POST check compares with GitHub now and answers the status after it
#[rt::test]
async fn post_check_compares_now() {
    let fetched = Rc::new(Cell::new(0));
    let counted = fetched.clone();
    let fetch = fetch_fn(move |_, _| {
        counted.set(counted.get() + 1);
        async { Response::from_json(&json!({ "status": "behind", "behind_by": 2, "ahead_by": 0, "base_commit": { "sha": "b".repeat(40) } }), ()) }
    });
    let h = harness(true, Some(fetch));
    let response = h.app.inject(Inject::post(self_update_routes::CHECK)).await.unwrap();
    assert_eq!(response.status_code, 200, "{}", response.body());
    let status = response.json().unwrap();
    assert_eq!(fetched.get(), 1);
    assert_eq!(status["behindBy"], 2);
    assert!(status["checkedAt"].is_string());
    h.app.close().await.unwrap();
}

/// POST starts one update; a second answers 409 busy
#[rt::test]
async fn post_starts_one_update() {
    let h = harness(true, None);
    let first = h.app.inject(Inject::post(self_update_routes::STATUS)).await.unwrap();
    assert_eq!(first.status_code, 202, "{}", first.body());
    let started = first.json().unwrap();
    assert_eq!(started["started"], true);
    assert!(is_iso_time(&started["requestedAt"]), "requestedAt is an ISO time");
    assert!(rt::fs::exists(&h.request_path).await);

    let second = h.app.inject(Inject::post(self_update_routes::STATUS)).await.unwrap();
    assert_eq!(second.status_code, 409);
    let body = second.json().unwrap();
    assert_eq!(body["code"], "SELF_UPDATE_BUSY");
    assert!(body["message"].is_string());
    assert!(is_iso_time(&body["requestedAt"]), "when the pending update began, to follow it");
    h.app.close().await.unwrap();
}

/// POST answers 409 unavailable when the install cannot update itself
#[rt::test]
async fn post_is_unavailable_without_an_updater() {
    let h = harness(false, None);
    let response = h.app.inject(Inject::post(self_update_routes::STATUS)).await.unwrap();
    assert_eq!(response.status_code, 409);
    assert_eq!(response.json().unwrap()["code"], "SELF_UPDATE_UNAVAILABLE");
    assert!(!rt::fs::exists(&h.request_path).await);
    h.app.close().await.unwrap();
}
