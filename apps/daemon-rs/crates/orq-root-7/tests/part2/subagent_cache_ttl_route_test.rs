//! Port of apps/daemon/src/subagent-cache-ttl-route.test.ts
//!
//! `GET /api/usage/subagent-cache-ttl` through the daemon's own router: it answers for the mode stored in app.json at the time of the
//! request, and on the remote transport only to an authenticated client.
use crate::support::{REMOTE, body, server};
use fastify::Inject;
use orq_auth_1::auth::testing::test_auth_sessions;
use orq_root_1::subagent_cache_ttl::{SubagentCacheTtlController, SubagentCacheTtlControllerOptions};
use orq_root_7::daemon_index::Services;
use rt::testing::temp_dir;
use serde_json::json;
use std::rc::Rc;

/// the status route answers for the stored mode, to authenticated clients only
#[rt::test]
async fn the_status_route_answers_for_the_stored_mode_to_authenticated_clients_only() {
    let root = temp_dir("orq-sub-ttl-route-");
    let auth = test_auth_sessions().await;
    let subagent_cache_ttl = SubagentCacheTtlController::new(SubagentCacheTtlControllerOptions {
        state_file: root.join("subagent-cache-ttl.json"),
        now: Rc::new(|| rt::date::parse_ms("2026-10-11T00:00:00Z").unwrap()),
        requests: Rc::new(|_| None),
        logger: None,
    });
    let services =
        Services { subagent_cache_ttl: Some(subagent_cache_ttl), auth_sessions: Some(auth.auth_sessions.clone()), ..Default::default() };
    let app = server(&root, services, REMOTE);
    let get = || Inject::get("/api/usage/subagent-cache-ttl");

    assert_eq!(app.inject(get()).await.unwrap().status_code, 401);

    // No app.json group at all is the default: auto. Usage is not ready yet.
    let cases = [
        (r#"{"agents":{"claudeSubagentCacheTtl":"5m"}}"#, "5m", "5m"),
        (r#"{"agents":{"claudeSubagentCacheTtl":"1h"}}"#, "1h", "1h"),
        ("{}", "auto", "5m"),
    ];
    for (stored, mode, ttl) in cases {
        root.write("app.json", stored);
        let answer = app.inject(get().header("authorization", auth.bearer.as_str())).await.unwrap();
        assert_eq!(body(&answer), json!({ "mode": mode, "ttl": ttl, "lastCheck": null, "nextCheckAt": null }));
    }
    app.close().await.unwrap();
}
