//! Port of apps/daemon/src/repo-identities/routes.test.ts
//!
//! The routes on the daemon's two servers. The file's other tests, which mount the routes alone, are in the module's own crate:
//! `orq-repo-identities-1`, `repo_identities/routes_test.rs`.
use crate::support::{LOCAL, REMOTE, Root, body, call, server};
use fastify::Inject;
use orq_api_5::api_pkg::repo_identity_routes as routes;
use orq_auth_1::auth::testing::{TestAuthSessions, test_auth_sessions};
use orq_repo_identities_1::repo_identities::service::{RepoIdentitiesService, RepoIdentitiesServiceOptions};
use orq_root_7::daemon_index::{CreateServerOptions, Services};
use rt::console::silent;
use rt::uri::encode_uri_component;
use serde_json::json;

const KEY: &str = "github.com/acme/site";

/// the daemon serves the routes on both transports; the remote one requires the bearer, ?token= included
#[rt::test]
async fn both_transports_serve_the_routes_and_the_remote_one_requires_the_bearer() {
    let root = Root::new("orquester-repo-identity-server-", &[]);
    let service = RepoIdentitiesService::new(RepoIdentitiesServiceOptions {
        file: root.join("repo-identities.json"),
        icons_dir: root.join("icons"),
        logger: Some(silent()),
    });
    service.load().await;
    service.set_emoji(&json!(KEY), &json!("🦷")).await.unwrap();
    let TestAuthSessions { auth_sessions, bearer, .. } = test_auth_sessions().await;
    let build = |options: CreateServerOptions| {
        let services = Services { repo_identities: Some(service.clone()), auth_sessions: Some(auth_sessions.clone()), ..Services::default() };
        server(&root.path, services, options)
    };
    let (local, remote) = (build(LOCAL), build(REMOTE));

    let listed = call(&local, "GET", routes::LIST).await;
    assert_eq!(listed.status_code, 200);
    assert_eq!(body(&listed)["identities"][0]["repoKey"], KEY);
    let icon = format!("{}?repoKey={KEY}", routes::ICON);
    let token = bearer.strip_prefix("Bearer ").expect("a bearer");
    for url in [routes::LIST.to_owned(), format!("{icon}&token={}", encode_uri_component(token))] {
        assert_eq!(call(&remote, "GET", &url).await.status_code, 401, "{url}");
    }
    let authed = async |url: &str| remote.inject(Inject::get(url).header("authorization", bearer.as_str())).await.unwrap();
    assert_eq!(authed(routes::LIST).await.status_code, 200);
    let missing = authed(&icon).await;
    assert_eq!(missing.status_code, 404, "{}", missing.body());
    assert_eq!(body(&missing)["code"], "ICON_NOT_FOUND");
    assert!(body(&missing)["message"].as_str().is_some_and(|message| !message.is_empty()));
    local.close().await.unwrap();
    remote.close().await.unwrap();
}
