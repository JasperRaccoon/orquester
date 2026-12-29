//! Port of apps/daemon/src/github-links/service.test.ts
//!
//! GitHub link previews: mapping, caching, dedupe, the concurrency cap, error mapping and the token's whereabouts, all against a
//! scripted fetch. Nothing here reaches the network. The clock is paused: `advance` is TS's `now += …`.
use super::*;
use rt::Error;
use rt::fetch::{FetchFn, FetchOverrideGuard, Headers, Response, ResponseInit, fetch_fn, override_fetch};
use rt::promise::{all, tick};
use rt::time::{advance, mock_now};
use serde_json::json;
use std::collections::HashMap;

const TOKEN: &str = "ghp_super_secret_token_value";
const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const PULL_PATH: &str = "/repos/acme/app/pulls/12";
const ISSUE_PATH: &str = "/repos/acme/app/issues/7";
const COMMIT_PATH: &str = "/repos/acme/app/commits/0123456";

fn pull_of(owner: &str, repo: &str, number: i64) -> GitHubPreviewTarget {
    GitHubPreviewTarget::Pull { owner: owner.into(), repo: repo.into(), number }
}
fn pull() -> GitHubPreviewTarget {
    pull_of("acme", "app", 12)
}
fn issue() -> GitHubPreviewTarget {
    GitHubPreviewTarget::Issue { owner: "acme".into(), repo: "app".into(), number: 7 }
}
fn commit() -> GitHubPreviewTarget {
    GitHubPreviewTarget::Commit { owner: "acme".into(), repo: "app".into(), sha: "0123456".into() }
}

struct Call {
    url: String,
    authorization: Option<String>,
}

#[derive(Clone)]
enum Reply {
    Answer { status: u16, body: Option<Value>, headers: Vec<(&'static str, String)> },
    Fails(Error),
}
fn answer(status: u16, body: Value) -> Reply {
    Reply::Answer { status, body: Some(body), headers: vec![] }
}

fn pull_json(overrides: Value) -> Value {
    let mut pull = json!({
        "number": 12,
        "html_url": "https://github.com/acme/app/pull/12",
        "title": "Add the thing",
        "state": "open",
        "draft": false,
        "merged_at": null,
        "closed_at": null,
        "created_at": "2026-10-01T00:00:00Z",
        "updated_at": "2026-10-02T00:00:00Z",
        "user": { "login": "octocat" },
        "comments": 2,
        "review_comments": 3,
        "additions": 10,
        "deletions": 4,
        "changed_files": 2,
        "head": { "ref": "feature", "sha": HEAD, "label": "fork:feature", "repo": { "owner": { "login": "fork" } } },
        "base": { "ref": "main", "repo": { "owner": { "login": "acme" } } }
    });
    json::spread(pull.as_object_mut().unwrap(), &overrides);
    pull
}
fn closed_pull() -> Reply {
    answer(200, pull_json(json!({ "state": "closed" })))
}

fn checks_path() -> String {
    format!("/repos/acme/app/commits/{HEAD}/check-runs?per_page=100")
}
fn checks() -> Reply {
    answer(
        200,
        json!({
            "total_count": 9,
            "check_runs": [
                { "status": "completed", "conclusion": "success" },
                { "status": "completed", "conclusion": "failure" },
                { "status": "in_progress", "conclusion": null },
                { "status": "completed", "conclusion": "skipped" },
                { "status": "completed", "conclusion": "success" },
                { "status": "completed", "conclusion": "timed_out" },
                { "status": "completed", "conclusion": "cancelled" },
                { "status": "completed", "conclusion": "neutral" },
                { "status": "queued", "conclusion": "success" }
            ]
        }),
    )
}

type Calls = Rc<RefCell<Vec<Call>>>;

/// A fetch answering by URL suffix: the replies of a route in order, the last one for good. Unknown URLs are a test failure, not a
/// network call.
fn scripted(routes: Vec<(&str, Vec<Reply>)>) -> (Calls, FetchFn) {
    let calls = Calls::default();
    let routes: RefCell<HashMap<String, VecDeque<Reply>>> =
        RefCell::new(routes.into_iter().map(|(path, replies)| (path.to_owned(), replies.into())).collect());
    let log = calls.clone();
    let fetch = fetch_fn(move |url, init| {
        let headers = Headers::new(init.headers).unwrap();
        log.borrow_mut().push(Call { url: url.clone(), authorization: headers.get("authorization").map(str::to_owned) });
        let path = url.replace("https://api.github.com", "");
        let mut routes = routes.borrow_mut();
        let replies = routes.get_mut(&path).unwrap_or_else(|| panic!("unexpected request {path}"));
        let reply = if replies.len() > 1 { replies.pop_front().unwrap() } else { replies[0].clone() };
        async move {
            match reply {
                Reply::Fails(error) => Err(error),
                Reply::Answer { status, body, headers } => {
                    let mut all = vec![("content-type", "application/json".to_owned())];
                    all.extend(headers);
                    let init = ResponseInit { status, headers: all.into(), ..Default::default() };
                    match body {
                        None => Response::new((), init),
                        Some(body) => Response::new(json::stringify(&body), init),
                    }
                }
            }
        }
    });
    (calls, fetch)
}

#[derive(Default)]
struct Warnings(RefCell<Vec<String>>);
impl Logger for Warnings {
    fn warn(&self, line: &str) {
        self.0.borrow_mut().push(line.into());
    }
}

struct Harness {
    svc: Rc<GitHubLinkPreviewService>,
    warnings: Rc<Warnings>,
    resolved: Rc<RefCell<Vec<ResolveGitHubCredentialInput>>>,
    _fetch: FetchOverrideGuard,
}
impl Harness {
    async fn preview(&self, target: &GitHubPreviewTarget) -> Result<GitHubLinkPreview> {
        self.svc.preview(target, None).await
    }
    async fn pull(&self, target: &GitHubPreviewTarget) -> GitHubPullPreview {
        match self.preview(target).await.unwrap() {
            GitHubLinkPreview::Pull(pull) => pull,
            other => panic!("not a pull: {other:?}"),
        }
    }
    async fn refusal(&self, target: &GitHubPreviewTarget) -> GitHubLinkPreviewError {
        let error = self.preview(target).await.expect_err("expected a refusal");
        error.downcast_ref::<GitHubLinkPreviewError>().unwrap_or_else(|| panic!("{error:?}")).clone()
    }
}

fn service_with(fetch: FetchFn, credential: Option<GitHubReadCredential>, max_concurrent: Option<usize>) -> Harness {
    let guard = override_fetch(fetch);
    let (warnings, resolved) = (Rc::new(Warnings::default()), Rc::new(RefCell::new(vec![])));
    let log = resolved.clone();
    let mut options = GitHubLinkPreviewServiceOptions::new(Rc::new(move |input| {
        log.borrow_mut().push(input);
        let credential = credential.clone();
        Box::pin(async move { Ok(credential) })
    }));
    options.max_concurrent = max_concurrent;
    options.logger = Some(warnings.clone());
    Harness { svc: GitHubLinkPreviewService::new(options), warnings, resolved, _fetch: guard }
}
fn service(fetch: FetchFn) -> Harness {
    service_with(fetch, None, None)
}
fn gh1() -> GitHubReadCredential {
    GitHubReadCredential { account_id: "gh1".into(), token: TOKEN.into() }
}

/// previews an open PR with its branches and a checks summary
#[rt::test(paused)]
async fn previews_an_open_pr_with_its_branches_and_a_checks_summary() {
    let (calls, fetch) = scripted(vec![(PULL_PATH, vec![answer(200, pull_json(json!({})))]), (&checks_path(), vec![checks()])]);
    let preview = service(fetch).pull(&pull()).await;
    assert_eq!(preview.title, "Add the thing");
    assert_eq!(preview.state, GitHubItemState::Open);
    assert_eq!(preview.author.as_deref(), Some("octocat"));
    assert_eq!(preview.comments, 5);
    assert_eq!(preview.head_ref.as_deref(), Some("feature"));
    assert_eq!(preview.base_ref.as_deref(), Some("main"));
    assert_eq!(preview.head_label.as_deref(), Some("fork:feature"));
    assert_eq!(preview.additions, Some(10));
    assert_eq!(preview.checks, Some(GitHubChecksSummary { total: 9, passed: 2, failed: 3, pending: 2, skipped: 2 }));
    assert_eq!(calls.borrow().len(), 2);
    assert!(calls.borrow().iter().all(|call| call.authorization.is_none()), "anonymous without a credential");
}

/// maps draft, merged and closed PRs, and skips checks once closed
#[rt::test(paused)]
async fn maps_draft_merged_and_closed_prs_and_skips_checks_once_closed() {
    let states = [
        (json!({ "draft": true }), GitHubItemState::Draft),
        (json!({ "state": "closed", "merged_at": "2026-10-03T00:00:00Z" }), GitHubItemState::Merged),
        (json!({ "state": "closed" }), GitHubItemState::Closed),
    ];
    for (overrides, expected) in states {
        let (calls, fetch) = scripted(vec![(PULL_PATH, vec![answer(200, pull_json(overrides))]), (&checks_path(), vec![checks()])]);
        let preview = service(fetch).pull(&pull()).await;
        assert_eq!(preview.state, expected);
        let draft = expected == GitHubItemState::Draft;
        assert_eq!(calls.borrow().len(), if draft { 2 } else { 1 }, "{expected}");
        if !draft {
            assert_eq!(preview.checks, None);
        }
    }
}

/// still previews a PR whose checks cannot be read
#[rt::test(paused)]
async fn still_previews_a_pr_whose_checks_cannot_be_read() {
    let refused = answer(403, json!({ "message": "Resource not accessible" }));
    let (_, fetch) = scripted(vec![(PULL_PATH, vec![answer(200, pull_json(json!({})))]), (&checks_path(), vec![refused])]);
    assert_eq!(service(fetch).pull(&pull()).await.checks, None);
}

/// previews an issue, and reads an /issues/N that is a PR as the PR
#[rt::test(paused)]
async fn previews_an_issue_and_reads_an_issues_n_that_is_a_pr_as_the_pr() {
    let body = json!({
        "html_url": "https://github.com/acme/app/issues/7",
        "title": "It breaks",
        "state": "closed",
        "state_reason": "not_planned",
        "user": { "login": "reporter" },
        "comments": 4,
        "created_at": "2026-09-01T00:00:00Z",
        "closed_at": "2026-09-02T00:00:00Z"
    });
    let (_, fetch) = scripted(vec![(ISSUE_PATH, vec![answer(200, body)])]);
    let GitHubLinkPreview::Issue(preview) = service(fetch).preview(&issue()).await.unwrap() else { panic!("not an issue") };
    assert_eq!(preview.state, GitHubIssueState::Closed);
    assert_eq!(preview.state_reason, Some(GitHubIssueStateReason::NotPlanned));
    assert_eq!(preview.comments, 4);

    let (_, fetch) = scripted(vec![
        (ISSUE_PATH, vec![answer(200, json!({ "title": "x", "state": "closed", "pull_request": { "url": "…" } }))]),
        ("/repos/acme/app/pulls/7", vec![answer(200, pull_json(json!({ "number": 7, "state": "closed", "merged_at": "2026-10-03T00:00:00Z" })))]),
    ]);
    let as_pull = service(fetch).pull(&issue()).await;
    assert_eq!(as_pull.number, 7);
    assert_eq!(as_pull.state, GitHubItemState::Merged);
}

/// previews a commit with its headline and body
#[rt::test(paused)]
async fn previews_a_commit_with_its_headline_and_body() {
    let body = json!({
        "sha": SHA,
        "html_url": format!("https://github.com/acme/app/commit/{SHA}"),
        "author": null,
        "commit": {
            "message": "fix: the thing\r\n\r\nLonger explanation.\r\n",
            "author": { "name": "Jane Doe", "date": "2026-10-01T00:00:00Z" },
            "committer": { "date": "2026-10-01T01:00:00Z" }
        }
    });
    let (_, fetch) = scripted(vec![(COMMIT_PATH, vec![answer(200, body)])]);
    let GitHubLinkPreview::Commit(preview) = service(fetch).preview(&commit()).await.unwrap() else { panic!("not a commit") };
    assert_eq!(preview.sha, SHA);
    assert_eq!(preview.title, "fix: the thing");
    assert_eq!(preview.body, "Longer explanation.");
    assert_eq!(preview.author.as_deref(), Some("Jane Doe"));
    assert_eq!(preview.committed_at.as_deref(), Some("2026-10-01T01:00:00Z"));
}

/// never trusts a non-GitHub html_url
#[rt::test(paused)]
async fn never_trusts_a_non_github_html_url() {
    let body = pull_json(json!({ "html_url": "https://evil.example/x", "state": "closed" }));
    let (_, fetch) = scripted(vec![(PULL_PATH, vec![answer(200, body)])]);
    assert_eq!(service(fetch).pull(&pull()).await.url, "https://github.com/acme/app/pull/12");
}

/// caches by state: open briefly, closed longer, commits longest
#[rt::test(paused)]
async fn caches_by_state_open_briefly_closed_longer_commits_longest() {
    mock_now(1_000_000);
    let (calls, fetch) = scripted(vec![
        (PULL_PATH, vec![closed_pull()]),
        (ISSUE_PATH, vec![answer(200, json!({ "title": "open one", "state": "open" }))]),
        (COMMIT_PATH, vec![answer(200, json!({ "sha": SHA, "commit": { "message": "m" } }))]),
    ]);
    let h = service(fetch);
    let count = |suffix: &str| calls.borrow().iter().filter(|call| call.url.ends_with(suffix)).count();

    h.preview(&pull()).await.unwrap();
    h.preview(&issue()).await.unwrap();
    h.preview(&commit()).await.unwrap();
    advance(60_000).await;
    h.preview(&pull()).await.unwrap();
    h.preview(&issue()).await.unwrap();
    assert_eq!(count("/pulls/12"), 1);
    assert_eq!(count("/issues/7"), 1);
    advance(2 * 60_000).await;
    h.preview(&issue()).await.unwrap();
    assert_eq!(count("/issues/7"), 2, "an open issue re-reads after the short TTL");
    h.preview(&pull()).await.unwrap();
    assert_eq!(count("/pulls/12"), 1, "a closed PR is still cached");
    advance(10 * 60_000).await;
    h.preview(&pull()).await.unwrap();
    assert_eq!(count("/pulls/12"), 2);
    h.preview(&commit()).await.unwrap();
    assert_eq!(count("/commits/0123456"), 1);
    advance(30 * 60_000).await;
    h.preview(&commit()).await.unwrap();
    assert_eq!(count("/commits/0123456"), 2);
}

/// Every one of `targets` asked for at once.
fn ask_all(svc: &Rc<GitHubLinkPreviewService>, targets: Vec<GitHubPreviewTarget>) -> Vec<Promise<Result<GitHubLinkPreview>>> {
    let ask = |target| {
        let svc = svc.clone();
        rt::spawn(async move { svc.preview(&target, None).await })
    };
    targets.into_iter().map(ask).collect()
}

/// shares one read between concurrent asks
#[rt::test(paused)]
async fn shares_one_read_between_concurrent_asks() {
    let gate: Deferred<()> = Deferred::new();
    let requests = Rc::new(Cell::new(0));
    let (count, release) = (requests.clone(), gate.promise());
    let h = service(fetch_fn(move |_, _| {
        count.set(count.get() + 1);
        let release = release.clone();
        async move {
            release.await;
            Response::from_json(&pull_json(json!({ "state": "closed" })), 200)
        }
    }));
    let asks = ask_all(&h.svc, vec![pull(), pull(), pull_of("ACME", "App", 12)]);
    // Every ask has to reach the in-flight map before the read settles.
    tick().await;
    gate.resolve(());
    let previews = all(asks).await.unwrap();
    assert_eq!(requests.get(), 1);
    assert_eq!(previews.len(), 3);
    assert!(previews.iter().all(|preview| matches!(preview, GitHubLinkPreview::Pull(pull) if pull.title == "Add the thing")));
}

/// runs at most maxConcurrent reads at once
#[rt::test(paused)]
async fn runs_at_most_max_concurrent_reads_at_once() {
    let (active, peak) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
    let releases: Rc<RefCell<VecDeque<Deferred<()>>>> = Rc::default();
    let (running, most, gates) = (active.clone(), peak.clone(), releases.clone());
    let fetch = fetch_fn(move |url, _| {
        running.set(running.get() + 1);
        most.set(most.get().max(running.get()));
        let gate = Deferred::new();
        gates.borrow_mut().push_back(gate.clone());
        let running = running.clone();
        async move {
            gate.promise().await;
            running.set(running.get() - 1);
            let number: i64 = re!(r"pulls\/(\d+)").exec(&url).unwrap().str(1).parse().unwrap();
            Response::from_json(&pull_json(json!({ "number": number, "state": "closed" })), 200)
        }
    });
    let h = service_with(fetch, None, Some(2));
    let asks = ask_all(&h.svc, (1..=5).map(|number| pull_of("acme", "app", number)).collect());
    let mut settled = 0;
    while settled < 5 {
        tick().await;
        let next = releases.borrow_mut().pop_front();
        if let Some(next) = next {
            next.resolve(());
            settled += 1;
        }
    }
    all(asks).await.unwrap();
    assert_eq!(peak.get(), 2);
}

/// maps 404 to NOT_FOUND and caches it
#[rt::test(paused)]
async fn maps_404_to_not_found_and_caches_it() {
    mock_now(0);
    let (calls, fetch) = scripted(vec![(PULL_PATH, vec![answer(404, json!({ "message": "Not Found" }))])]);
    let h = service(fetch);
    let error = h.refusal(&pull()).await;
    assert_eq!(error.code, GitHubLinkPreviewErrorCode::NotFound);
    assert_eq!(error.status, 404);
    assert!(error.message.contains("private repository"));
    h.refusal(&pull()).await;
    assert_eq!(calls.borrow().len(), 1);
    advance(10 * 60_000).await;
    h.refusal(&pull()).await;
    assert_eq!(calls.borrow().len(), 2);
}

/// maps a spent quota to RATE_LIMITED and stops calling until it resets
#[rt::test(paused)]
async fn maps_a_spent_quota_to_rate_limited_and_stops_calling_until_it_resets() {
    let now = 1_700_000_000_000;
    mock_now(now);
    let reset = now / 1000 + 120;
    let spent = Reply::Answer {
        status: 403,
        body: Some(json!({ "message": "API rate limit exceeded" })),
        headers: vec![("x-ratelimit-remaining", "0".into()), ("x-ratelimit-reset", reset.to_string())],
    };
    let (calls, fetch) = scripted(vec![(PULL_PATH, vec![spent]), (ISSUE_PATH, vec![answer(200, json!({ "title": "t", "state": "open" }))])]);
    let h = service(fetch);
    let error = h.refusal(&pull()).await;
    assert_eq!(error.code, GitHubLinkPreviewErrorCode::RateLimited);
    assert_eq!(error.status, 429);
    assert!(error.retry_after_ms.is_some_and(|wait| (100_000..=120_000).contains(&wait)), "{error:?}");
    // Another item on the same credential is refused without a call.
    assert_eq!(h.refusal(&issue()).await.code, GitHubLinkPreviewErrorCode::RateLimited);
    assert_eq!(calls.borrow().len(), 1);
    advance(121_000).await;
    assert!(matches!(h.preview(&issue()).await.unwrap(), GitHubLinkPreview::Issue(issue) if issue.title == "t"));
}

/// reads 429 with Retry-After as RATE_LIMITED
#[rt::test(paused)]
async fn reads_429_with_retry_after_as_rate_limited() {
    let reply = Reply::Answer { status: 429, body: None, headers: vec![("retry-after", "90".into())] };
    let (_, fetch) = scripted(vec![(PULL_PATH, vec![reply])]);
    let error = service(fetch).refusal(&pull()).await;
    assert_eq!(error.code, GitHubLinkPreviewErrorCode::RateLimited);
    assert_eq!(error.retry_after_ms, Some(90_000));
}

/// a cached RATE_LIMITED answer names the wait that is left
#[rt::test(paused)]
async fn a_cached_rate_limited_answer_names_the_wait_that_is_left() {
    mock_now(0);
    let reply = Reply::Answer { status: 429, body: None, headers: vec![("retry-after", "900".into())] };
    let (calls, fetch) = scripted(vec![(PULL_PATH, vec![reply])]);
    let h = service(fetch);
    assert_eq!(h.refusal(&pull()).await.retry_after_ms, Some(900_000));
    advance(14 * 60_000).await;
    let again = h.refusal(&pull()).await;
    assert_eq!((again.code, again.retry_after_ms), (GitHubLinkPreviewErrorCode::RateLimited, Some(60_000)));
    assert_eq!(calls.borrow().len(), 1);
}

/// maps network failures and 5xx to UPSTREAM, cached briefly
#[rt::test(paused)]
async fn maps_network_failures_and_5xx_to_upstream_cached_briefly() {
    mock_now(0);
    let replies = vec![Reply::Fails(Error::type_error("fetch failed")), Reply::Answer { status: 502, body: None, headers: vec![] }, closed_pull()];
    let (calls, fetch) = scripted(vec![(PULL_PATH, replies)]);
    let h = service(fetch);
    assert_eq!(h.refusal(&pull()).await.code, GitHubLinkPreviewErrorCode::Upstream);
    h.refusal(&pull()).await;
    assert_eq!(calls.borrow().len(), 1);
    advance(60_000).await;
    let upstream = h.refusal(&pull()).await;
    assert_eq!(upstream.code, GitHubLinkPreviewErrorCode::Upstream);
    assert!(upstream.message.contains("HTTP 502"), "{}", upstream.message);
    advance(60_000).await;
    assert_eq!(h.pull(&pull()).await.title, "Add the thing");
}

/// uses the stored token only in the Authorization header, never in a URL, message or preview
#[rt::test(paused)]
async fn uses_the_stored_token_only_in_the_authorization_header() {
    let (calls, fetch) = scripted(vec![
        (PULL_PATH, vec![answer(200, pull_json(json!({})))]),
        (&checks_path(), vec![checks()]),
        (ISSUE_PATH, vec![answer(404, json!({ "message": format!("Bad credentials {TOKEN}") }))]),
    ]);
    let h = service_with(fetch, Some(gh1()), None);
    let preview = h.svc.preview(&pull(), Some("/w/ws/app")).await.unwrap();
    assert_eq!(h.resolved.borrow()[0], ResolveGitHubCredentialInput { owner: "acme".into(), project_path: Some("/w/ws/app".into()) });
    let bearer = format!("Bearer {TOKEN}");
    assert!(calls.borrow().iter().all(|call| call.authorization.as_deref() == Some(&bearer)));
    assert!(calls.borrow().iter().all(|call| !call.url.contains(TOKEN)));
    assert!(!json::stringify(&preview).contains(TOKEN));
    let error = h.refusal(&issue()).await;
    assert!(!error.message.contains(TOKEN));
    assert!(!error.message.contains("private repository"), "an authenticated 404 does not suggest connecting an account");
    assert!(h.warnings.0.borrow().iter().all(|warning| !warning.contains(TOKEN)));
}

/// falls back to one anonymous read when GitHub refuses the token
#[rt::test(paused)]
async fn falls_back_to_one_anonymous_read_when_github_refuses_the_token() {
    let (calls, fetch) = scripted(vec![(PULL_PATH, vec![answer(401, json!({ "message": "Bad credentials" })), closed_pull()])]);
    let h = service_with(fetch, Some(gh1()), None);
    assert_eq!(h.pull(&pull()).await.title, "Add the thing");
    let sent: Vec<_> = calls.borrow().iter().map(|call| call.authorization.clone()).collect();
    assert_eq!(sent, [Some(format!("Bearer {TOKEN}")), None]);
}

/// an anonymous 403 that is no rate limit reads as NOT_FOUND
#[rt::test(paused)]
async fn an_anonymous_403_that_is_no_rate_limit_reads_as_not_found() {
    let (_, fetch) = scripted(vec![(PULL_PATH, vec![answer(403, json!({ "message": "Repository access blocked" }))])]);
    assert_eq!(service(fetch).refusal(&pull()).await.code, GitHubLinkPreviewErrorCode::NotFound);
}

fn silent_service(resolve_credential: ResolveGitHubCredential) -> Rc<GitHubLinkPreviewService> {
    let mut options = GitHubLinkPreviewServiceOptions::new(resolve_credential);
    options.logger = Some(rt::console::silent());
    GitHubLinkPreviewService::new(options)
}

/// keeps separate cache entries per credential
#[rt::test(paused)]
async fn keeps_separate_cache_entries_per_credential() {
    let (calls, fetch) = scripted(vec![(PULL_PATH, vec![closed_pull()])]);
    let _fetch = override_fetch(fetch);
    let credential: Rc<RefCell<Option<GitHubReadCredential>>> = Rc::default();
    let current = credential.clone();
    let svc = silent_service(Rc::new(move |_| {
        let credential = current.borrow().clone();
        Box::pin(async move { Ok(credential) })
    }));
    svc.preview(&pull(), None).await.unwrap();
    credential.replace(Some(gh1()));
    svc.preview(&pull(), None).await.unwrap();
    svc.preview(&pull(), None).await.unwrap();
    assert_eq!(calls.borrow().len(), 2);
}

/// treats a failing credential lookup as anonymous
#[rt::test(paused)]
async fn treats_a_failing_credential_lookup_as_anonymous() {
    let (calls, fetch) = scripted(vec![(PULL_PATH, vec![closed_pull()])]);
    let _fetch = override_fetch(fetch);
    let svc = silent_service(Rc::new(|_| Box::pin(async { Err(Error::new("accounts.json is unreadable")) })));
    svc.preview(&pull(), None).await.unwrap();
    assert_eq!(calls.borrow()[0].authorization, None);
}

/// Not in the TS suite: an answer of any shape is read field by field; what is missing or odd costs only itself.
#[rt::test(paused)]
async fn an_odd_answer_costs_only_the_odd_fields() {
    let odd = json!({
        "title": 5, "state": "open", "draft": "yes", "user": ["octocat"], "comments": 1e300, "review_comments": 1e300, "additions": -1,
        "deletions": "4", "head": { "ref": "feature", "sha": "not a sha", "label": "x:feature", "repo": null }, "base": null
    });
    let (calls, fetch) = scripted(vec![(PULL_PATH, vec![answer(200, odd)]), (ISSUE_PATH, vec![answer(200, json!(["no", "object"]))])]);
    let h = service(fetch);
    let preview = h.pull(&pull()).await;
    assert_eq!((preview.title.as_str(), preview.state, preview.author), ("", GitHubItemState::Open, None));
    assert_eq!((preview.additions, preview.deletions, preview.changed_files), (None, None, None));
    assert_eq!((preview.head_ref.as_deref(), preview.head_label, preview.base_ref), (Some("feature"), None, None));
    assert!(preview.comments > 0);
    assert_eq!(calls.borrow().len(), 1, "no checks without a full head sha");
    let GitHubLinkPreview::Issue(preview) = h.preview(&issue()).await.unwrap() else { panic!("not an issue") };
    assert_eq!((preview.title.as_str(), preview.state), ("", GitHubIssueState::Open));
    assert_eq!(preview.url, "https://github.com/acme/app/issues/7");
}
