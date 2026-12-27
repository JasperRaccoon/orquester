//! Port of apps/daemon/src/providers/polling.test.ts
//!
//! The polling listings behind the git trigger (pull requests, releases): each provider's mapping from recorded-shape API payloads
//! (./fixtures), ETag/304 handling, auth/scope/rate-limit errors. Every request goes to a stubbed `fetch`: nothing here reaches a
//! forge.
use crate::providers::bitbucket_cloud::BITBUCKET_CLOUD_PROVIDER;
use crate::providers::bitbucket_server::BITBUCKET_SERVER_PROVIDER;
use crate::providers::github::GITHUB_PROVIDER;
use crate::providers::rate_gate::reset_rate_gates;
use crate::providers::types::{
    ConditionalListOptions, ConditionalPage, GitProvider, GitRemoteError, GitRemoteErrorKind, ParsedRepo, ProviderCreds, PullRequestInfo, PullRequestState,
    ReleaseInfo, retry_after_ms,
};
use rt::Result;
use rt::fetch::{FetchOverrideGuard, Headers, Response, ResponseInit, fetch_fn, override_fetch};
use rt::json::{self, Value};
use rt::url::Url;
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

fn fixture(name: &str) -> String {
    rt::testing::fixture(&format!("providers/fixtures/{name}"))
}

/// Every URL and its headers, while the stub is in place; dropping it also forgets the gates, so that one test's 429 does not leave
/// its host paused for the next.
struct Stub {
    seen: Rc<RefCell<Vec<(String, Headers)>>>,
    _guard: FetchOverrideGuard,
}
impl Drop for Stub {
    fn drop(&mut self) {
        reset_rate_gates();
    }
}
impl Stub {
    fn count(&self) -> usize {
        self.seen.borrow().len()
    }
    fn url(&self, index: usize) -> String {
        self.seen.borrow()[index].0.clone()
    }
    /// A header of the first request.
    fn header(&self, name: &str) -> Option<String> {
        self.seen.borrow()[0].1.get(name).map(str::to_owned)
    }
}
/// Answer every fetch with `respond(url)`, recording the URL and headers sent.
fn stub_fetch(respond: impl Fn(&str) -> Response + 'static) -> Stub {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let log = seen.clone();
    let guard = override_fetch(fetch_fn(move |url, init| {
        let answer = respond(&url);
        log.borrow_mut().push((url, Headers::new(init.headers).unwrap()));
        async move { Ok(answer) }
    }));
    Stub { seen, _guard: guard }
}

fn json_with(body: impl Into<String>, status: u16, headers: &[(&str, &str)]) -> Response {
    let mut all = vec![("content-type", "application/json")];
    all.extend(headers);
    Response::new(body.into(), ResponseInit { status, headers: all.into(), ..Default::default() }).unwrap()
}
fn json(body: impl Into<String>, status: u16) -> Response {
    json_with(body, status, &[])
}
fn not_modified() -> Response {
    Response::new((), 304).unwrap()
}

fn repo(owner: &str, repo: &str) -> ParsedRepo {
    ParsedRepo { owner: owner.into(), repo: repo.into() }
}
fn token(token: &str) -> ProviderCreds {
    ProviderCreds { token: token.into(), ..Default::default() }
}
fn bb(token: &str, email: &str) -> ProviderCreds {
    ProviderCreds { token: token.into(), email: Some(email.into()), ..Default::default() }
}
fn dc(token: &str, base_url: &str) -> ProviderCreds {
    ProviderCreds { token: token.into(), base_url: Some(base_url.into()), ..Default::default() }
}
fn no_opts() -> ConditionalListOptions {
    ConditionalListOptions::default()
}
fn with_etag(etag: &str) -> ConditionalListOptions {
    ConditionalListOptions { etag: Some(etag.into()), known_open: None }
}
fn with_known_open(ids: &[i64]) -> ConditionalListOptions {
    ConditionalListOptions { etag: None, known_open: Some(ids.into()) }
}
#[track_caller]
fn page_of<T>(page: ConditionalPage<T>) -> (Option<String>, Vec<T>) {
    match page {
        ConditionalPage::Page { etag, items, .. } => (etag, items),
        ConditionalPage::NotModified => panic!("not modified"),
    }
}
#[track_caller]
fn remote<T>(result: Result<T>) -> GitRemoteError {
    result.err().expect("a failure").downcast_ref::<GitRemoteError>().expect("a GitRemoteError").clone()
}
fn params(url: &Url) -> Vec<(String, String)> {
    url.search_params().iter().map(|(name, value)| (name.to_owned(), value.to_owned())).collect()
}
fn mock_date() -> i64 {
    rt::time::mock_now(rt::date::parse_ms("2026-09-28T10:00:00Z").unwrap());
    rt::time::now_ms()
}

// --- GitHub ------------------------------------------------------------------

/// github: pulls map open/merged/closed, newest-updated first, with the ETag
#[rt::test]
async fn github_pulls_map_states_and_the_etag() {
    let stub = stub_fetch(|_| json_with(fixture("github-pulls.json"), 200, &[("etag", "W/\"abc123\"")]));
    let page = GITHUB_PROVIDER.list_pull_requests(Some(&token("ghp_test")), &repo("octo-org", "hello-world"), &no_opts()).await.unwrap();
    let request = Url::parse(&stub.url(0)).unwrap();
    assert_eq!(request.origin() + request.pathname(), "https://api.github.com/repos/octo-org/hello-world/pulls");
    let expected = [("state", "all"), ("sort", "updated"), ("direction", "desc"), ("per_page", "50")];
    assert_eq!(params(&request), expected.map(|(name, value)| (name.to_owned(), value.to_owned())));
    assert_eq!(stub.header("authorization").as_deref(), Some("Bearer ghp_test"));
    assert_eq!(stub.header("if-none-match"), None);
    let (etag, items) = page_of(page);
    assert_eq!(etag.as_deref(), Some("W/\"abc123\""));
    assert_eq!(
        items[0],
        PullRequestInfo {
            number: 42,
            title: "Add retry to the uploader".into(),
            body: "Retries 5xx responses with backoff.\r\n\r\nFixes #40".into(),
            url: "https://github.com/octo-org/hello-world/pull/42".into(),
            author: "octocat".into(),
            head: "feature/retry".into(),
            base: "main".into(),
            head_sha: "6dcb09b5b57875f334f61aebed695e2e4193db5e".into(),
            state: PullRequestState::Open,
            updated_at: "2026-09-27T08:00:00Z".into(),
        }
    );
    let rows: Vec<_> = items.iter().map(|pr| (pr.number, pr.state, &*pr.body)).collect();
    assert_eq!(
        rows,
        [
            (42, PullRequestState::Open, "Retries 5xx responses with backoff.\r\n\r\nFixes #40"),
            (41, PullRequestState::Merged, ""),
            (39, PullRequestState::Closed, ""),
        ]
    );
}

/// github: a matching ETag is sent as If-None-Match and a 304 is notModified
#[rt::test]
async fn github_a_304_is_not_modified() {
    let stub = stub_fetch(|_| not_modified());
    let page = GITHUB_PROVIDER.list_pull_requests(Some(&token("ghp_test")), &repo("o", "r"), &with_etag("W/\"abc123\"")).await.unwrap();
    assert_eq!(page, ConditionalPage::NotModified);
    assert_eq!(stub.header("if-none-match").as_deref(), Some("W/\"abc123\""));
}

/// github: anonymous reads send no Authorization header
#[rt::test]
async fn github_anonymous_reads_send_no_authorization() {
    let stub = stub_fetch(|_| json("[]", 200));
    let page = GITHUB_PROVIDER.list_pull_requests(None, &repo("o", "r"), &no_opts()).await.unwrap();
    assert_eq!(stub.header("authorization"), None);
    assert_eq!(page, ConditionalPage::of(vec![]));
}

/// github: releases map drafts, prereleases and a nameless release
#[rt::test]
async fn github_releases_map() {
    let stub = stub_fetch(|_| json_with(fixture("github-releases.json"), 200, &[("etag", "\"rel1\"")]));
    let page = GITHUB_PROVIDER.list_releases(Some(&token("t")), &repo("octo-org", "hello-world"), &no_opts()).await.unwrap();
    assert_eq!(stub.url(0), "https://api.github.com/repos/octo-org/hello-world/releases?per_page=50");
    let (etag, items) = page_of(page);
    assert_eq!(etag.as_deref(), Some("\"rel1\""));
    let tag_url = |tag: &str| format!("https://github.com/octo-org/hello-world/releases/tag/{tag}");
    assert_eq!(
        items,
        [
            ReleaseInfo {
                id: "180000002".into(),
                name: "v2.0.0-rc.1".into(),
                tag: "v2.0.0-rc.1".into(),
                body: "Release candidate.".into(),
                url: tag_url("v2.0.0-rc.1"),
                prerelease: true,
                draft: false,
                published_at: Some("2026-09-27T09:05:00Z".into()),
            },
            ReleaseInfo {
                id: "180000001".into(),
                name: "Hello World 1.4".into(),
                tag: "v1.4.0".into(),
                body: "## Changes\n- faster\n".into(),
                url: tag_url("v1.4.0"),
                prerelease: false,
                draft: false,
                published_at: Some("2026-09-01T09:10:00Z".into()),
            },
            ReleaseInfo {
                id: "180000003".into(),
                name: "2.0 (draft)".into(),
                tag: "v2.0.0".into(),
                body: String::new(),
                url: tag_url("untagged-3f2a"),
                prerelease: false,
                draft: true,
                published_at: None,
            },
        ]
    );
}

/// A 403 that says the quota is spent until two minutes from `now`.
fn quota_spent(now: i64) -> Stub {
    let reset = (now / 1000 + 120).to_string();
    let body = r#"{"message":"API rate limit exceeded"}"#;
    stub_fetch(move |_| json_with(body, 403, &[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", &reset)]))
}

/// github: a spent rate limit is a 429 rate_limited error with the reset
#[rt::test(paused)]
async fn github_a_spent_quota_is_rate_limited() {
    let _stub = quota_spent(mock_date());
    let error = remote(GITHUB_PROVIDER.list_pull_requests(None, &repo("o", "r"), &no_opts()).await);
    assert_eq!((error.kind, error.status, error.http_status), (GitRemoteErrorKind::RateLimited, 429, Some(403)));
    assert_eq!(error.retry_after_ms, Some(120_000.0));
}

/// github: a bad token is a 400 auth error; a missing repo a not_found
#[rt::test]
async fn github_bad_token_and_missing_repo() {
    let _stub = stub_fetch(|_| json(r#"{"message":"Bad credentials"}"#, 401));
    let error = remote(GITHUB_PROVIDER.list_releases(Some(&token("bad")), &repo("o", "r"), &no_opts()).await);
    assert_eq!((error.kind, error.status), (GitRemoteErrorKind::Auth, 400));
    let _stub = stub_fetch(|_| json(r#"{"message":"Not Found"}"#, 404));
    let error = remote(GITHUB_PROVIDER.list_pull_requests(None, &repo("o", "r"), &no_opts()).await);
    assert_eq!((error.kind, error.status), (GitRemoteErrorKind::NotFound, 502));
}

// --- Bitbucket Cloud ---------------------------------------------------------

/// bitbucket cloud: pullrequests map OPEN/MERGED/DECLINED with the abbreviated head hash
#[rt::test]
async fn cloud_pull_requests_map() {
    let stub = stub_fetch(|_| json(fixture("bitbucket-cloud-pullrequests.json"), 200));
    let creds = bb("ATATTfake", "me@example.invalid");
    let page = BITBUCKET_CLOUD_PROVIDER.list_pull_requests(Some(&creds), &repo("acme", "web-app"), &no_opts()).await.unwrap();
    let request = Url::parse(&stub.url(0)).unwrap();
    assert_eq!(request.origin() + request.pathname(), "https://api.bitbucket.org/2.0/repositories/acme/web-app/pullrequests");
    let search = request.search_params();
    let mut states = search.get_all("state");
    states.sort_unstable();
    assert_eq!(states, ["DECLINED", "MERGED", "OPEN"]);
    assert_eq!(search.get("sort"), Some("-updated_on"));
    assert_eq!(search.get("pagelen"), Some("50"));
    assert_eq!(stub.header("authorization"), Some(format!("Basic {}", rt::base64::encode("me@example.invalid:ATATTfake"))));
    let (etag, items) = page_of(page);
    assert_eq!(etag, None);
    assert_eq!(
        items[0],
        PullRequestInfo {
            number: 17,
            title: "Fix login redirect".into(),
            body: "Redirects back to the page the user came from.".into(),
            url: "https://bitbucket.org/acme/web-app/pull-requests/17".into(),
            author: "jdoe".into(),
            head: "bugfix/login-redirect".into(),
            base: "main".into(),
            head_sha: "1a2b3c4d5e6f".into(),
            state: PullRequestState::Open,
            updated_at: "2026-09-27T14:02:03.654321+00:00".into(),
        }
    );
    let rows: Vec<_> = items.iter().map(|pr| (pr.number, pr.state, &*pr.author, &*pr.base)).collect();
    assert_eq!(
        rows,
        [
            (17, PullRequestState::Open, "jdoe", "main"),
            (16, PullRequestState::Merged, "Build Bot", "main"),
            (15, PullRequestState::Closed, "jdoe", "develop"),
        ]
    );
}

/// bitbucket cloud: a token without read:pullrequest is a missing_scope error
#[rt::test]
async fn cloud_missing_scope() {
    let _stub = stub_fetch(|_| json(fixture("bitbucket-cloud-missing-scope.json"), 403));
    let error = remote(BITBUCKET_CLOUD_PROVIDER.list_pull_requests(Some(&bb("t", "e@example.invalid")), &repo("a", "b"), &no_opts()).await);
    assert_eq!((error.kind, error.status), (GitRemoteErrorKind::MissingScope, 400));
    assert!(error.message.contains("read:pullrequest"));
}

/// bitbucket cloud: a plain 401 stays an auth error; anonymous and 304 work
#[rt::test]
async fn cloud_401_anonymous_and_304() {
    let _stub = stub_fetch(|_| json(r#"{"type":"error","error":{"message":"Unauthorized"}}"#, 401));
    let error = remote(BITBUCKET_CLOUD_PROVIDER.list_pull_requests(Some(&bb("t", "e@example.invalid")), &repo("a", "b"), &no_opts()).await);
    assert_eq!((error.kind, error.status), (GitRemoteErrorKind::Auth, 400));
    let stub = stub_fetch(|_| not_modified());
    let page = BITBUCKET_CLOUD_PROVIDER.list_pull_requests(None, &repo("a", "b"), &with_etag("\"e1\"")).await.unwrap();
    assert_eq!(page, ConditionalPage::NotModified);
    assert_eq!(stub.header("authorization"), None);
    assert_eq!(stub.header("if-none-match").as_deref(), Some("\"e1\""));
}

/// bitbucket cloud and server have no releases
#[rt::test]
async fn bitbucket_has_no_releases() {
    let stub = stub_fetch(|_| json("{}", 200));
    let cloud = BITBUCKET_CLOUD_PROVIDER.list_releases(None, &repo("a", "b"), &no_opts()).await.unwrap();
    assert_eq!(cloud, ConditionalPage::Page { etag: None, items: vec![], unsupported: true });
    let server = BITBUCKET_SERVER_PROVIDER.list_releases(Some(&dc("t", "https://h")), &repo("a", "b"), &no_opts()).await.unwrap();
    assert_eq!(server, ConditionalPage::Page { etag: None, items: vec![], unsupported: true });
    assert_eq!(stub.count(), 0);
}

// --- Bitbucket Server / DC ---------------------------------------------------

/// bitbucket server: pull-requests map states and sort by updatedDate
#[rt::test]
async fn server_pull_requests_map_and_sort() {
    let all = json::parse(&fixture("bitbucket-server-pull-requests.json")).unwrap();
    let stub = stub_fetch(move |url| {
        let found = rt::re!(r"state=([A-Z]+)").exec(url);
        let state = found.as_ref().map(|found| found.str(1));
        let values: Vec<&Value> = all["values"].as_array().unwrap().iter().filter(|pr| pr["state"].as_str() == state).collect();
        json(json!({ "isLastPage": true, "values": values }).to_string(), 200)
    });
    let creds = dc("dc-token", "https://bb.corp.example/bitbucket/");
    let page = BITBUCKET_SERVER_PROVIDER.list_pull_requests(Some(&creds), &repo("PRJ", "api"), &no_opts()).await.unwrap();
    for index in 0..stub.count() {
        let url = Url::parse(&stub.url(index)).unwrap();
        assert_eq!(url.origin(), "https://bb.corp.example");
        assert_eq!(url.pathname(), "/bitbucket/rest/api/1.0/projects/PRJ/repos/api/pull-requests");
    }
    assert_eq!(stub.header("authorization").as_deref(), Some("Bearer dc-token"));
    let (_, items) = page_of(page);
    let rows: Vec<_> = items.iter().map(|pr| (pr.number, pr.state, pr.updated_at.clone())).collect();
    assert_eq!(
        rows,
        [
            (100, PullRequestState::Merged, rt::date::iso(1_758_990_000_000)),
            (101, PullRequestState::Open, rt::date::iso(1_758_960_000_000)),
            (99, PullRequestState::Closed, rt::date::iso(1_758_100_000_000)),
        ]
    );
    assert_eq!(
        items.iter().find(|pr| pr.number == 101),
        Some(&PullRequestInfo {
            number: 101,
            title: "PROJ-12 Add health endpoint".into(),
            body: "Adds /health.".into(),
            url: "https://bb.corp.example/bitbucket/projects/PRJ/repos/api/pull-requests/101".into(),
            author: "jdoe".into(),
            head: "feature/health".into(),
            base: "master".into(),
            head_sha: "0a1b2c3d4e5f60718293a4b5c6d7e8f901234567".into(),
            state: PullRequestState::Open,
            updated_at: rt::date::iso(1_758_960_000_000),
        })
    );
}

/// bitbucket server: every OPEN page is read (a long-lived PR never drops off) and a PR last seen open is looked up
#[rt::test]
async fn server_reads_every_open_page_and_looks_up_the_missing() {
    fn pr(id: i64, state: &str, updated: i64) -> Value {
        json!({
            "id": id,
            "title": format!("PR {id}"),
            "state": state,
            "updatedDate": updated,
            "fromRef": { "displayId": format!("f/{id}"), "latestCommit": format!("{id:0>40}") },
            "toRef": { "displayId": "master" }
        })
    }
    let stub = stub_fetch(|url| {
        let (body, status) = if url.contains("state=OPEN") && url.ends_with("start=0") {
            (json!({ "isLastPage": false, "nextPageStart": 50, "values": [pr(300, "OPEN", 30)] }), 200)
        } else if url.contains("state=OPEN") && url.ends_with("start=50") {
            // The oldest open PR, created long ago: on a creation-ordered `state=ALL` page it had dropped off.
            (json!({ "isLastPage": true, "values": [pr(3, "OPEN", 5)] }), 200)
        } else if url.contains("state=") {
            (json!({ "isLastPage": true, "values": [] }), 200)
        } else if url.ends_with("/pull-requests/7") {
            (pr(7, "MERGED", 40), 200)
        } else if url.ends_with("/pull-requests/8") {
            (json!({ "errors": [{ "message": "gone" }] }), 404)
        } else {
            (json!({}), 500)
        };
        json(body.to_string(), status)
    });
    let page =
        BITBUCKET_SERVER_PROVIDER.list_pull_requests(Some(&dc("t", "https://h")), &repo("PRJ", "api"), &with_known_open(&[3, 7, 8])).await.unwrap();
    let (etag, items) = page_of(page);
    let rows: Vec<_> = items.iter().map(|pr| (pr.number, pr.state)).collect();
    assert_eq!(rows, [(7, PullRequestState::Merged), (300, PullRequestState::Open), (3, PullRequestState::Open)]);
    assert_eq!(etag, None);
    assert!(!stub.seen.borrow().iter().any(|(url, _)| url.ends_with("/pull-requests/3")), "a PR the listing holds is not looked up");
}

/// bitbucket server: needs an account; personal projects keep the ~; a 403 is auth
#[rt::test]
async fn server_needs_an_account() {
    let error = remote(BITBUCKET_SERVER_PROVIDER.list_pull_requests(None, &repo("PRJ", "api"), &no_opts()).await);
    assert_eq!(error.kind, GitRemoteErrorKind::Unsupported);
    let stub = stub_fetch(|_| json(r#"{"errors":[{"message":"no"}]}"#, 403));
    let error = remote(BITBUCKET_SERVER_PROVIDER.list_pull_requests(Some(&dc("t", "https://h")), &repo("~jdoe", "site"), &no_opts()).await);
    assert_eq!((error.kind, error.status), (GitRemoteErrorKind::Auth, 400));
    assert!(stub.url(0).contains("/projects/~jdoe/repos/site/pull-requests"));
}

// --- Rate limits: one pause per host and account -------------------------------

/// bitbucket cloud: a 429 is not retried; it pauses the account, and later requests fail fast
#[rt::test(paused)]
async fn cloud_a_429_pauses_the_account() {
    mock_date();
    let account = bb("t", "e@example.invalid");
    let stub = stub_fetch(|_| json_with(r#"{"type":"error"}"#, 429, &[("retry-after", "30")]));
    let error = remote(BITBUCKET_CLOUD_PROVIDER.list_pull_requests(Some(&account), &repo("a", "b"), &no_opts()).await);
    assert_eq!((error.kind, error.retry_after_ms), (GitRemoteErrorKind::RateLimited, Some(30_000.0)));
    assert_eq!(stub.count(), 1, "one 429, no retries into the limit");

    // Another repo's poll on the same account: refused at once, with what is left of the pause.
    let error = remote(BITBUCKET_CLOUD_PROVIDER.list_pull_requests(Some(&account), &repo("a", "c"), &no_opts()).await);
    assert_eq!((error.kind, error.retry_after_ms), (GitRemoteErrorKind::RateLimited, Some(30_000.0)));
    // A user's request on the same account says how long to wait instead of adding a request.
    let error = remote(BITBUCKET_CLOUD_PROVIDER.list_repos(&account).await);
    assert_eq!(error.status, 429);
    assert!(rt::re!(r"^Bitbucket is rate limiting this account; try again in \d+ s\.$").test(&error.message), "{}", error.message);
    assert_eq!(stub.count(), 1);

    // Another account (and anonymous reads) have their own quota.
    let _stub = stub_fetch(|_| json(r#"{"values":[]}"#, 200));
    let page = BITBUCKET_CLOUD_PROVIDER.list_pull_requests(None, &repo("a", "b"), &no_opts()).await.unwrap();
    assert_eq!(page, ConditionalPage::of(vec![]));
}

/// bitbucket cloud: a 429 without Retry-After pauses for 60 s
#[rt::test(paused)]
async fn cloud_a_429_without_retry_after_pauses_60_s() {
    mock_date();
    let _stub = stub_fetch(|_| json(r#"{"type":"error"}"#, 429));
    let error = remote(BITBUCKET_CLOUD_PROVIDER.list_pull_requests(Some(&bb("t", "e@example.invalid")), &repo("a", "b"), &no_opts()).await);
    assert_eq!(error.retry_after_ms, Some(60_000.0));
}

/// bitbucket server: a 429 reads Retry-After and stops the rest of the poll's pages
#[rt::test]
async fn server_a_429_stops_the_poll() {
    let stub = stub_fetch(|_| json_with(r#"{"errors":[]}"#, 429, &[("retry-after", "120")]));
    let account = dc("t", "https://bb.corp.example/bitbucket");
    let error = remote(BITBUCKET_SERVER_PROVIDER.list_pull_requests(Some(&account), &repo("PRJ", "api"), &with_known_open(&[1, 2, 3])).await);
    assert_eq!((error.kind, error.retry_after_ms), (GitRemoteErrorKind::RateLimited, Some(120_000.0)));
    assert_eq!(stub.count(), 1);
    let error = remote(BITBUCKET_SERVER_PROVIDER.list_pull_requests(Some(&account), &repo("PRJ", "web"), &no_opts()).await);
    assert_eq!(error.kind, GitRemoteErrorKind::RateLimited);
    assert_eq!(stub.count(), 1, "the instance is paused for this account");
}

/// github: a spent quota pauses the account until its reset; other answers start no pause
#[rt::test(paused)]
async fn github_a_spent_quota_pauses_the_account() {
    let stub = quota_spent(mock_date());
    assert!(GITHUB_PROVIDER.list_releases(Some(&token("ghp_a")), &repo("o", "r"), &no_opts()).await.is_err());
    let error = remote(GITHUB_PROVIDER.list_pull_requests(Some(&token("ghp_a")), &repo("o", "other"), &no_opts()).await);
    assert_eq!((error.kind, error.retry_after_ms), (GitRemoteErrorKind::RateLimited, Some(120_000.0)));
    assert_eq!(stub.count(), 1);

    let fine = stub_fetch(|_| json(r#"{"message":"Not Found"}"#, 404));
    for _ in 0..2 {
        assert!(GITHUB_PROVIDER.list_pull_requests(Some(&token("ghp_b")), &repo("o", "r"), &no_opts()).await.is_err());
    }
    assert_eq!(fine.count(), 2, "a 404 pauses nothing");
}

/// retryAfterMs reads seconds and HTTP dates
#[test]
fn retry_after_reads_seconds_and_dates() {
    assert_eq!(retry_after_ms(Some("30"), None), Some(30_000.0));
    assert_eq!(retry_after_ms(None, None), None);
    assert_eq!(retry_after_ms(Some("nonsense"), None), None);
    let now = rt::date::parse_ms("2026-09-28T10:00:00Z");
    assert_eq!(retry_after_ms(Some("Mon, 28 Sep 2026 10:01:00 GMT"), now), Some(60_000.0));
}
