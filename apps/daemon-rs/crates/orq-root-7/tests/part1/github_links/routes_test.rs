//! Port of apps/daemon/src/github-links/routes.test.ts
//!
//! Route-level coverage for GET /api/github/link-preview: the URL is re-parsed on the daemon, the refusal envelope, Retry-After, and the
//! bearer gate on the remote transport. Inject only: nothing listens, nothing reaches GitHub.
use crate::support::{LOCAL, REMOTE, call, q, resolved, server};
use async_trait::async_trait;
use fastify::{Fastify, FastifyOptions, Inject, InjectResponse};
use orq_api_5::api_pkg::{GitHubLinkPreview, GitHubLinkPreviewErrorCode, GitHubPreviewTarget, github_link_routes};
use orq_auth_1::auth::testing::test_auth_sessions;
use orq_github_links_1::github_links::routes::{GitHubLinkRoutesDeps, register_git_hub_link_routes};
use orq_github_links_1::github_links::service::{GitHubLinkPreviewError, GitHubLinkPreviews};
use orq_root_7::daemon_index::Services;
use rt::json::{Value, from_value};
use rt::testing::temp_dir;
use rt::{Error, Result};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

const TOKEN: &str = "ghp_route_secret";

fn preview() -> Value {
    json!({
        "kind": "issue",
        "owner": "acme",
        "repo": "app",
        "number": 7,
        "url": "https://github.com/acme/app/issues/7",
        "title": "It breaks",
        "state": "open",
        "stateReason": null,
        "author": "octocat",
        "createdAt": null,
        "updatedAt": null,
        "closedAt": null,
        "comments": 0
    })
}

/// Answers every read with `answer` and records what was asked.
struct Previews {
    answer: Box<dyn Fn() -> Result<GitHubLinkPreview>>,
    seen: RefCell<Vec<(GitHubPreviewTarget, Option<String>)>>,
}
#[async_trait(?Send)]
impl GitHubLinkPreviews for Previews {
    async fn preview(&self, target: &GitHubPreviewTarget, project_path: Option<&str>) -> Result<GitHubLinkPreview> {
        self.seen.borrow_mut().push((target.clone(), project_path.map(str::to_owned)));
        (self.answer)()
    }
}
fn previews(answer: impl Fn() -> Result<GitHubLinkPreview> + 'static) -> Rc<Previews> {
    Rc::new(Previews { answer: Box::new(answer), seen: RefCell::default() })
}

struct Harness {
    app: Fastify,
    service: Rc<Previews>,
}
fn harness(answer: impl Fn() -> Result<GitHubLinkPreview> + 'static) -> Harness {
    let app = Fastify::new(FastifyOptions::default());
    let service = previews(answer);
    register_git_hub_link_routes(&app, GitHubLinkRoutesDeps { service: service.clone() });
    Harness { app, service }
}
impl Harness {
    async fn get(&self, query: &[(&str, &str)]) -> InjectResponse {
        let request = query.iter().fold(Inject::get(github_link_routes::PREVIEW), |request, (name, value)| request.query(name, value));
        self.app.inject(request).await.unwrap()
    }
}

/// answers the preview for a GitHub PR, issue or commit link, with the project path
#[rt::test]
async fn answers_the_preview_with_the_project_path() {
    let h = harness(|| from_value(preview()));
    let response = h.get(&[("url", "https://github.com/acme/app/issues/7#issuecomment-1"), ("projectPath", "/w/ws/app")]).await;
    assert_eq!(response.status_code, 200);
    assert_eq!(response.json().unwrap(), json!({ "preview": preview() }));
    let issue = GitHubPreviewTarget::Issue { owner: "acme".into(), repo: "app".into(), number: 7 };
    assert_eq!(h.service.seen.borrow()[0], (issue, Some("/w/ws/app".into())));
    h.get(&[("url", "https://github.com/acme/app/pull/3/commits/abcdef1")]).await;
    let commit = GitHubPreviewTarget::Commit { owner: "acme".into(), repo: "app".into(), sha: "abcdef1".into() };
    assert_eq!(h.service.seen.borrow()[1], (commit, None));
    h.app.close().await.unwrap();
}

/// refuses anything that is not a GitHub PR, issue or commit link without reading
#[rt::test]
async fn refuses_anything_that_is_not_a_preview_link_without_reading() {
    let h = harness(|| from_value(preview()));
    for url in [
        "",
        "https://github.com/acme/app",
        "https://github.com/acme/app/blob/main/a.ts",
        "https://github.com.evil.example/acme/app/pull/1",
        "https://gitlab.com/g/p/-/merge_requests/1",
        "http://169.254.169.254/latest/meta-data",
        &"x".repeat(5000),
    ] {
        let response = h.get(&[("url", url)]).await;
        assert_eq!(response.status_code, 400, "{url}");
        assert_eq!(response.json().unwrap()["code"], "INVALID_LINK");
    }
    assert_eq!(h.get(&[]).await.status_code, 400);
    assert!(h.service.seen.borrow().is_empty());
    h.app.close().await.unwrap();
}

/// maps refusals to statuses with { code, message } and Retry-After on a 429
#[rt::test]
async fn maps_refusals_to_statuses_and_retry_after_on_a_429() {
    use GitHubLinkPreviewErrorCode::{NotFound, RateLimited, Upstream};
    let refusal = |code, message: &str, wait| Error::from(GitHubLinkPreviewError::new(code, message, wait));
    let cases = [
        (refusal(NotFound, "acme/app#7 was not found.", None), 404, "NOT_FOUND"),
        (refusal(RateLimited, "GitHub's rate limit is spent.", Some(61_500)), 429, "RATE_LIMITED"),
        (refusal(Upstream, "GitHub could not be read.", None), 502, "UPSTREAM"),
        (Error::new(format!("boom {TOKEN}")), 502, "UPSTREAM"),
    ];
    for (error, status, code) in cases {
        let h = harness(move || Err(error.clone()));
        let response = h.get(&[("url", "https://github.com/acme/app/pull/1")]).await;
        assert_eq!(response.status_code, status, "{code}");
        let body = response.json().unwrap();
        assert_eq!(body["code"], code);
        assert!(!body["message"].as_str().unwrap().is_empty());
        assert!(!response.body().contains(TOKEN), "an unexpected error's text never reaches the client");
        if status == 429 {
            assert_eq!(body["retryAfterMs"], 61_500);
            assert_eq!(response.header("retry-after"), Some("62"));
        } else {
            assert_eq!(response.header("retry-after"), None);
        }
        h.app.close().await.unwrap();
    }
}

/// the remote transport requires the bearer; the local one does not
#[rt::test]
async fn the_remote_transport_requires_the_bearer_and_the_local_one_does_not() {
    let root = temp_dir("orquester-github-link-routes-");
    let auth = test_auth_sessions().await;
    let build = |options| {
        let services = Services {
            github_links: Some(previews(|| from_value(preview()))),
            auth_sessions: Some(auth.auth_sessions.clone()),
            ..Services::default()
        };
        server(resolved(root.path(), root.path()), services, options)
    };
    let (local, remote) = (build(LOCAL), build(REMOTE));
    let url = format!("{}?url={}", github_link_routes::PREVIEW, q("https://github.com/acme/app/issues/7"));
    assert_eq!(call(&local, "GET", &url).await.status_code, 200);
    assert_eq!(call(&remote, "GET", &url).await.status_code, 401);
    let authed = remote.inject(Inject::get(&url).header("authorization", auth.bearer.as_str())).await.unwrap();
    assert_eq!(authed.status_code, 200);
    assert_eq!(authed.json().unwrap()["preview"]["title"], "It breaks");
    local.close().await.unwrap();
    remote.close().await.unwrap();
}
