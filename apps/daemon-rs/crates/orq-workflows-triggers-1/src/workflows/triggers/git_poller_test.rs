//! Port of apps/daemon/src/workflows/triggers/git-poller.test.ts
use super::*;
use crate::workflows::triggers::test_support::{FakeHost, MemoryState, advance, fake_host, memory_state, node, silent_logger, workflow};
use orq_api_5::api_pkg::{GitTriggerPayload, GitTriggerRelease, Workflow, WorkflowNode};
use orq_providers_1::providers::types::{GitRemoteError, GitRemoteErrorKind, PullRequestState};
use orq_root_3::workflows::git_remote::LsRemoteTag;
use orq_workflows_testing_1::workflows::testing::fakes::ManualClock;
use rt::Deferred;
use rt::json;

const S: i64 = 1_000;
const URL: &str = "https://github.com/acme/app.git";
const BB_URL: &str = "git@bitbucket.org:acme/app.git";

fn sha(c: &str) -> String {
    c.repeat(40)
}

#[derive(Clone, Debug, PartialEq)]
struct LsCall {
    account_id: Option<String>,
    url: String,
    default_branch: Option<bool>,
}
#[derive(Clone, Debug, PartialEq)]
struct PrCall {
    account_id: Option<String>,
    url: String,
    etag: Option<String>,
}

struct FakeRemote {
    heads: RefCell<IndexMap<String, String>>,
    tags: RefCell<IndexMap<String, LsRemoteTag>>,
    default_branch: RefCell<Option<String>>,
    prs: RefCell<Vec<PullRequestInfo>>,
    releases: RefCell<Vec<ReleaseInfo>>,
    ls_calls: RefCell<Vec<LsCall>>,
    pr_calls: RefCell<Vec<PrCall>>,
    release_calls: Cell<usize>,
    known_open_calls: RefCell<Vec<Option<Vec<i64>>>>,
    ls_error: RefCell<Option<Error>>,
    pr_error: RefCell<Option<Error>>,
    /// When set, a request carrying this ETag answers 304.
    pr_etag: RefCell<Option<String>>,
    releases_unsupported: Cell<bool>,
    /// When set, `ls_remote` waits for it before anything else.
    gate: RefCell<Option<Promise<()>>>,
}
impl FakeRemote {
    fn new() -> Rc<Self> {
        Rc::new(Self {
            heads: RefCell::new(heads(&[("main", "a")])),
            tags: RefCell::default(),
            default_branch: RefCell::new(Some("main".into())),
            prs: RefCell::default(),
            releases: RefCell::default(),
            ls_calls: RefCell::default(),
            pr_calls: RefCell::default(),
            release_calls: Cell::new(0),
            known_open_calls: RefCell::default(),
            ls_error: RefCell::default(),
            pr_error: RefCell::default(),
            pr_etag: RefCell::default(),
            releases_unsupported: Cell::new(false),
            gate: RefCell::default(),
        })
    }
    fn push(&self, branch: &str, c: &str) {
        self.heads.borrow_mut().insert(branch.into(), sha(c));
    }
    fn ls_count(&self) -> usize {
        self.ls_calls.borrow().len()
    }
}
#[async_trait(?Send)]
impl GitRemoteReader for FakeRemote {
    async fn ls_remote(&self, account_id: Option<&str>, url: &str, opts: LsRemoteOptions) -> Result<LsRemoteResult> {
        let gate = self.gate.borrow().clone();
        if let Some(gate) = gate {
            gate.await;
        }
        let call = LsCall { account_id: account_id.map(str::to_owned), url: url.into(), default_branch: opts.default_branch };
        self.ls_calls.borrow_mut().push(call);
        if let Some(error) = self.ls_error.borrow().clone() {
            return Err(error);
        }
        let default_branch = self.default_branch.borrow().clone().filter(|_| opts.default_branch == Some(true));
        Ok(LsRemoteResult { heads: self.heads.borrow().clone(), tags: self.tags.borrow().clone(), default_branch })
    }
    async fn list_pull_requests(
        &self,
        account_id: Option<&str>,
        url: &str,
        opts: &ConditionalListOptions,
    ) -> Result<ConditionalPage<PullRequestInfo>> {
        let call = PrCall { account_id: account_id.map(str::to_owned), url: url.into(), etag: opts.etag.clone() };
        self.pr_calls.borrow_mut().push(call);
        self.known_open_calls.borrow_mut().push(opts.known_open.clone());
        if let Some(error) = self.pr_error.borrow().clone() {
            return Err(error);
        }
        let etag = self.pr_etag.borrow().clone();
        if etag.is_some() && opts.etag == etag {
            return Ok(ConditionalPage::NotModified);
        }
        Ok(ConditionalPage::Page { etag, items: self.prs.borrow().clone(), unsupported: false })
    }
    async fn list_releases(&self, _: Option<&str>, _: &str, _: &ConditionalListOptions) -> Result<ConditionalPage<ReleaseInfo>> {
        self.release_calls.set(self.release_calls.get() + 1);
        if self.releases_unsupported.get() {
            return Ok(ConditionalPage::unsupported());
        }
        Ok(ConditionalPage::of(self.releases.borrow().clone()))
    }
}

/// Branch → [`sha`] of the letter.
fn heads(heads: &[(&str, &str)]) -> IndexMap<String, String> {
    heads.iter().map(|(branch, c)| (branch.to_string(), sha(c))).collect()
}

fn git_trigger_on(id: &str, event: Value, repo: Value) -> WorkflowNode {
    node(id, WorkflowNodeType::TriggerGit, json!({ "repo": repo, "event": event }), None)
}

fn git_trigger(id: &str, event: Value) -> WorkflowNode {
    git_trigger_on(id, event, url_repo(URL))
}

fn url_repo(url: &str) -> Value {
    json!({ "kind": "url", "url": url })
}

fn push(branches: &[&str]) -> Value {
    json!({ "kind": "push", "branches": branches })
}

/// The workflow `wf`, whose only block is the trigger `g` on this event.
fn wf(event: Value) -> Vec<Rc<Workflow>> {
    vec![workflow("wf", vec![git_trigger("g", event)], None)]
}

/// A Bitbucket Cloud repo watched with an account for updated pull requests.
fn bitbucket_wf() -> Vec<Rc<Workflow>> {
    let repo = json!({ "kind": "url", "url": BB_URL, "accountId": "acc1" });
    vec![workflow("wf", vec![git_trigger_on("g", json!({ "kind": "pull_request", "actions": ["updated"] }), repo)], None)]
}

struct Setup {
    clock: Rc<ManualClock>,
    host: Rc<FakeHost>,
    state: Rc<MemoryState>,
    remote: Rc<FakeRemote>,
    poller: Rc<GitPoller>,
    _random: PollRandomGuard,
}
impl Setup {
    async fn run(&self, ms: i64) {
        advance(&self.clock, async || self.poller.idle().await, ms).await;
    }
    fn trigger(&self, workflow_id: &str, node_id: &str) -> GitTriggerState {
        self.poller.trigger_state(workflow_id, node_id).unwrap()
    }
    fn cursor(&self) -> GitTriggerCursor {
        self.state.get().git["wf:g"].clone()
    }
    fn payloads(&self) -> Vec<GitTriggerPayload> {
        self.host.fired().iter().map(payload).collect()
    }
    fn fired(&self) -> usize {
        self.host.fired().len()
    }
}

#[derive(Default)]
struct Opts {
    remote: Option<Rc<FakeRemote>>,
    state: Option<Rc<MemoryState>>,
    clock: Option<Rc<ManualClock>>,
    /// What the poller sees of `state`.
    poller_state: Option<Rc<dyn GitPollerState>>,
    logger: Option<Rc<dyn WorkflowLogger>>,
}

fn setup_with(workflows: Vec<Rc<Workflow>>, opts: Opts) -> Setup {
    let clock = opts.clock.unwrap_or_else(|| ManualClock::starting_at("2026-09-28T10:00:00.000Z"));
    let host = fake_host(workflows);
    let state = opts.state.unwrap_or_else(|| Rc::new(memory_state()));
    let remote = opts.remote.unwrap_or_else(FakeRemote::new);
    let by_url: ResolveRepo = Rc::new(|_, repo| {
        Box::pin(async move {
            Ok(match repo {
                GitRepoRef::Url { url, account_id, .. } => Some(ResolvedRepo { url, account_id }),
                _ => None,
            })
        })
    });
    let store: Rc<WorkflowStateStore> = (**state).clone();
    let poller = create_git_poller(GitPollerDeps {
        host: host.clone(),
        state: opts.poller_state.unwrap_or(store),
        remote: remote.clone(),
        resolve_repo: by_url,
        clock: clock.clone(),
        logger: opts.logger.unwrap_or_else(silent_logger),
    });
    Setup { clock, host, state, remote, poller, _random: mock_poll_random(|| 0.5) }
}

fn setup(workflows: Vec<Rc<Workflow>>) -> Setup {
    setup_with(workflows, Opts::default())
}

fn payload(request: &FireRequest) -> GitTriggerPayload {
    let WorkflowTriggerPayload::Git(payload) = &request.payload else { panic!("not a git event") };
    (**payload).clone()
}

fn branches(s: &Setup) -> Vec<String> {
    s.payloads().into_iter().filter_map(|payload| payload.branch).collect()
}

/// push: the first poll only baselines; a later push fires once with previousSha..sha
#[rt::test]
async fn push_baselines_then_fires_once() {
    let s = setup(wf(push(&["main"])));
    s.poller.start().await;
    s.run(5 * S).await;
    assert_eq!(s.remote.ls_count(), 1);
    assert_eq!(s.fired(), 0);
    assert!(s.cursor().baselined);
    assert_eq!(s.cursor().seen, IndexMap::from([("refs/heads/main".to_owned(), sha("a"))]));

    s.remote.push("main", "b");
    s.run(60 * S).await;
    assert_eq!(s.remote.ls_count(), 2);
    let fired = s.host.fired();
    assert_eq!(fired.len(), 1);
    assert_eq!((fired[0].workflow_id.as_str(), fired[0].trigger_node_id.as_deref()), ("wf", Some("g")));
    assert_eq!(fired[0].kind, WorkflowTriggerKind::Git);
    assert_eq!(
        json::to_value(&fired[0].payload),
        json!({
            "kind": "git",
            "event": "push",
            "repo": { "url": URL, "name": "acme/app" },
            "ref": "refs/heads/main",
            "sha": sha("b"),
            "previousSha": sha("a"),
            "branch": "main",
        })
    );

    s.run(60 * S).await;
    assert_eq!(s.fired(), 1, "an unchanged head fires nothing");
    let expected = GitTriggerState {
        baselined: true,
        last_poll_at: Some("2026-09-28T10:02:05.000Z".into()),
        last_error: None,
        failures: 0,
    };
    assert_eq!(s.trigger("wf", "g"), expected);
    s.poller.stop();
}

/// push: branch globs; a new matching branch fires with no previousSha; deleted branches are ignored
#[rt::test]
async fn push_branch_globs() {
    let s = setup(wf(push(&["release/*"])));
    s.remote.heads.replace(heads(&[("main", "a"), ("release/1.0", "1"), ("feature/x", "f"), ("release/1.0/hotfix", "h")]));
    s.poller.start().await;
    s.run(5 * S).await;
    assert_eq!(s.cursor().seen.keys().collect::<Vec<_>>(), ["refs/heads/release/1.0"]);

    s.remote.heads.replace(heads(&[
        ("main", "b"),
        ("release/1.0", "2"),
        ("release/2.0", "3"),
        ("feature/x", "g"),
        ("release/1.0/hotfix", "i"),
    ]));
    s.run(60 * S).await;
    let fired: Vec<_> = s.payloads().into_iter().map(|p| (p.branch.unwrap(), p.sha, p.previous_sha)).collect();
    assert_eq!(fired, [("release/1.0".into(), sha("2"), Some(sha("1"))), ("release/2.0".into(), sha("3"), None)]);
    s.remote.heads.borrow_mut().shift_remove("release/2.0");
    s.run(60 * S).await;
    assert_eq!(s.fired(), 2, "a deletion fires nothing");
    let seen = [("@moves".to_owned(), "2".to_owned()), ("refs/heads/release/1.0".to_owned(), sha("2"))];
    assert_eq!(s.cursor().seen, IndexMap::from(seen));
    s.poller.stop();
}

/// push: a move made before fires again, also after a changed filter
#[rt::test]
async fn a_push_made_before_fires_again() {
    let s = setup(wf(push(&["main"])));
    let fired = || s.payloads().into_iter().map(|p| (p.previous_sha.unwrap(), p.sha)).collect::<Vec<_>>();
    s.poller.start().await;
    s.run(5 * S).await;
    for head in ["b", "a", "b", "a"] {
        s.remote.push("main", head);
        s.run(60 * S).await;
    }
    let mut moves = [("a", "b"), ("b", "a"), ("a", "b"), ("b", "a")].map(|(from, to)| (sha(from), sha(to))).to_vec();
    assert_eq!(fired(), moves);

    s.host.put(wf(push(&["main", "dev"])).remove(0));
    s.run(10 * S).await;
    s.remote.push("main", "b");
    s.run(60 * S).await;
    moves.push((sha("a"), sha("b")));
    assert_eq!(fired(), moves);
    s.poller.stop();
}

/// push: branches [] watches the default branch, read only when unknown and every 10th poll
#[rt::test]
async fn push_without_branches_watches_the_default_one() {
    let s = setup(wf(push(&[])));
    s.remote.heads.replace(heads(&[("main", "a"), ("dev", "d")]));
    s.poller.start().await;
    s.run(5 * S).await;
    s.remote.heads.replace(heads(&[("main", "b"), ("dev", "e")]));
    s.run(60 * S).await;
    assert_eq!(branches(&s), ["main"]);
    s.run(9 * 60 * S).await;

    // The default branch moves to dev: noticed on the 20th poll and recorded silently; then pushes to dev fire.
    s.remote.default_branch.replace(Some("dev".into()));
    s.run(10 * 60 * S).await;
    assert_eq!(s.fired(), 1);
    s.remote.push("dev", "f");
    s.run(60 * S).await;
    assert_eq!(branches(&s), ["main", "dev"]);
    s.poller.stop();
}

/// tag: one run per new matching tag (version order), at most 10 per poll, the rest skipped; moved tags ignored
#[rt::test]
async fn tags_fire_in_version_order() {
    let s = setup(wf(json!({ "kind": "tag", "pattern": "v*" })));
    let tag = |name: &str, c: &str| {
        s.remote.tags.borrow_mut().insert(name.into(), LsRemoteTag { sha: sha(c), commit: sha(c) });
    };
    tag("v1.0", "0");
    tag("nightly", "n");
    s.poller.start().await;
    s.run(5 * S).await;
    for i in 1..=12 {
        let of = |c: &str| format!("{i:02}{}", c.repeat(38));
        s.remote.tags.borrow_mut().insert(format!("v1.{i}"), LsRemoteTag { sha: of("e"), commit: of("c") });
    }
    tag("v1.0", "9"); // moved
    tag("nightly-2", "m"); // not matching
    s.run(60 * S).await;
    let tags: Vec<_> = s.payloads().into_iter().filter_map(|p| p.tag).collect();
    assert_eq!(tags, ["v1.1", "v1.2", "v1.3", "v1.4", "v1.5", "v1.6", "v1.7", "v1.8", "v1.9", "v1.10"]);
    let skipped: Vec<_> = s.host.skipped().iter().map(|skip| (skip.reason, payload(&skip.request).tag.unwrap())).collect();
    assert_eq!(skipped, [(WorkflowRunSkipReason::Missed, "v1.11".into()), (WorkflowRunSkipReason::Missed, "v1.12".into())]);
    assert_eq!(
        json::to_value(&s.host.fired()[0].payload),
        json!({
            "kind": "git",
            "event": "tag",
            "repo": { "url": URL, "name": "acme/app" },
            "ref": "refs/tags/v1.1",
            "sha": format!("01{}", "c".repeat(38)),
            "tag": "v1.1",
        })
    );
    s.run(60 * S).await;
    assert_eq!(s.fired() + s.host.skipped().len(), 12, "nothing more on the next poll");
    s.poller.stop();
}

fn release(id: &str) -> ReleaseInfo {
    ReleaseInfo {
        id: id.into(),
        name: format!("Release {id}"),
        tag: format!("v{id}"),
        body: "notes".into(),
        url: format!("https://github.com/acme/app/releases/{id}"),
        prerelease: false,
        draft: false,
        published_at: Some("2026-09-28T10:00:00.000Z".into()),
    }
}

/// release: drafts never, pre-releases only when asked for
#[rt::test]
async fn releases_and_pre_releases() {
    let on = |include: bool| vec![git_trigger("g", json!({ "kind": "release", "includePrereleases": include }))];
    let s = setup(vec![workflow("stable", on(false), None), workflow("all", on(true), None)]);
    s.remote.releases.replace(vec![release("1")]);
    s.poller.start().await;
    s.run(5 * S).await;
    assert_eq!(s.remote.release_calls.get(), 1, "one listing shared by both triggers");
    let fired_of = |workflow: &str| -> Vec<String> {
        let fired = s.host.fired();
        fired.iter().filter(|r| r.workflow_id == workflow).map(|r| payload(r).release.unwrap().id).collect()
    };
    s.remote.releases.replace(vec![
        ReleaseInfo { draft: true, published_at: None, ..release("4") },
        ReleaseInfo { prerelease: true, ..release("3") },
        release("2"),
        release("1"),
    ]);
    s.run(120 * S).await;
    assert_eq!(fired_of("stable"), ["2"]);
    assert_eq!(fired_of("all"), ["2", "3"]);
    let expected = GitTriggerRelease {
        id: "2".into(),
        name: "Release 2".into(),
        tag: "v2".into(),
        body: "notes".into(),
        url: "https://github.com/acme/app/releases/2".into(),
        prerelease: false,
        ..Default::default()
    };
    assert_eq!(s.payloads()[0].release, Some(expected));
    // The pre-release is promoted: the stable trigger now sees it for the first time.
    s.remote.releases.replace(vec![release("3"), release("2"), release("1")]);
    s.run(120 * S).await;
    assert_eq!(fired_of("stable"), ["2", "3"]);
    assert_eq!(fired_of("all").len(), 2, "already fired for the pre-release");
    s.poller.stop();
}

/// release on a provider without releases shows an error and fires nothing
#[rt::test]
async fn releases_unsupported() {
    let s = setup(wf(json!({ "kind": "release", "includePrereleases": false })));
    s.remote.releases_unsupported.set(true);
    s.poller.start().await;
    s.run(5 * S).await;
    assert!(s.trigger("wf", "g").last_error.is_some_and(|error| !error.is_empty()));
    assert_eq!(s.fired(), 0);
    s.poller.stop();
}

fn pull(number: i64, state: PullRequestState, head_sha: &str) -> PullRequestInfo {
    PullRequestInfo {
        number,
        title: format!("Change {number}"),
        body: "body".into(),
        url: format!("https://github.com/acme/app/pull/{number}"),
        author: "dev".into(),
        head: format!("feature/{number}"),
        base: "main".into(),
        head_sha: head_sha.into(),
        state,
        updated_at: "2026-09-28T10:00:00.000Z".into(),
    }
}
use PullRequestState::{Closed, Merged, Open};

/// Each event's PR number and action.
fn pull_actions(s: &Setup) -> Vec<(i64, String)> {
    s.payloads().into_iter().filter_map(|p| p.pr).map(|pr| (pr.number, pr.action.as_str().to_owned())).collect()
}

/// pull_request: opened, updated, merged and closed; the base filter; payload and text
#[rt::test]
async fn pull_request_actions_and_base_filter() {
    let actions = ["opened", "updated", "merged", "closed"];
    let s = setup(wf(json!({ "kind": "pull_request", "actions": actions, "baseBranches": ["main"] })));
    let develop = |state, head: &str| PullRequestInfo { base: "develop".into(), ..pull(39, state, head) };
    s.remote.prs.replace(vec![pull(40, Open, &sha("a")), pull(41, Open, &sha("b")), develop(Open, &sha("c"))]);
    s.poller.start().await;
    s.run(5 * S).await;
    assert_eq!(s.fired(), 0);

    s.remote.prs.replace(vec![
        PullRequestInfo { title: "Add the thing".into(), ..pull(42, Open, &sha("d")) },
        pull(40, Open, &sha("e")),
        pull(41, Merged, &sha("b")),
        develop(Closed, &sha("c")),
    ]);
    s.run(120 * S).await;
    assert_eq!(pull_actions(&s), [(41, "merged".into()), (40, "updated".into()), (42, "opened".into())]);
    assert_eq!(
        json::to_value(&s.host.fired()[2].payload),
        json!({
            "kind": "git",
            "event": "pull_request",
            "repo": { "url": URL, "name": "acme/app" },
            "ref": "refs/heads/feature/42",
            "sha": sha("d"),
            "branch": "feature/42",
            "pr": {
                "number": 42,
                "title": "Add the thing",
                "body": "body",
                "url": "https://github.com/acme/app/pull/42",
                "author": "dev",
                "head": "feature/42",
                "base": "main",
                "action": "opened",
                "headSha": sha("d"),
            },
        })
    );
    s.remote.prs.replace(vec![pull(42, Closed, &sha("d")), pull(40, Open, &sha("e"))]);
    s.run(120 * S).await;
    assert_eq!(s.fired(), 4);
    s.poller.stop();
}

/// pull_request: Bitbucket Cloud's 12-char head sha compares consistently, first polls within 60 s and then every 180 s
#[rt::test]
async fn bitbucket_cloud_cadence_and_short_shas() {
    let s = setup(bitbucket_wf());
    s.remote.prs.replace(vec![pull(7, Open, "0123456789ab")]);
    let calls = || s.remote.pr_calls.borrow().len();
    s.poller.start().await;
    // A Bitbucket repo's first REST poll is spread over 60 s (random() is pinned at 0.5), not 10 s.
    s.run(30 * S - 1).await;
    assert_eq!(calls(), 0);
    s.run(1).await;
    assert_eq!(s.remote.pr_calls.borrow()[0], PrCall { account_id: Some("acc1".into()), url: BB_URL.into(), etag: None });
    s.run(180 * S - 1).await;
    assert_eq!(calls(), 1);
    s.run(1).await;
    assert_eq!(calls(), 2);
    assert_eq!(s.fired(), 0, "the same abbreviated sha is no update");
    s.remote.prs.replace(vec![pull(7, Open, "fedcba987654")]);
    s.run(180 * S).await;
    let shas: Vec<_> = s.payloads().into_iter().map(|p| p.pr.unwrap().head_sha).collect();
    assert_eq!(shas, ["fedcba987654"]);
    s.poller.stop();
}

fn etags(s: &Setup) -> Vec<WorkflowEtag> {
    s.state.get().etags.into_values().collect()
}

/// ETags: a baselined listing sends its ETag; a 304 fires nothing and still counts as a poll
#[rt::test]
async fn etags_and_304s() {
    let s = setup(wf(json!({ "kind": "pull_request", "actions": ["opened"] })));
    let etag = |text: &str| WorkflowEtag { etag: text.into(), body: Some(Value::Null) };
    let sent = || s.remote.pr_calls.borrow().iter().map(|call| call.etag.clone()).collect::<Vec<_>>();
    s.remote.pr_etag.replace(Some("W/\"1\"".into()));
    s.remote.prs.replace(vec![pull(1, Open, &sha("a"))]);
    s.poller.start().await;
    s.run(5 * S).await;
    assert_eq!(sent(), [None], "a baseline asks for the page");
    assert_eq!(etags(&s), [etag("W/\"1\"")]);
    s.run(120 * S).await;
    assert_eq!(sent(), [None, Some("W/\"1\"".into())]);
    assert_eq!(s.fired(), 0);
    assert_eq!(s.trigger("wf", "g").last_poll_at.as_deref(), Some("2026-09-28T10:02:05.000Z"));

    s.remote.pr_etag.replace(Some("W/\"2\"".into()));
    s.remote.prs.replace(vec![pull(2, Open, &sha("b")), pull(1, Open, &sha("a"))]);
    s.run(120 * S).await;
    assert_eq!(pull_actions(&s), [(2, "opened".into())]);
    assert_eq!(etags(&s), [etag("W/\"2\"")]);
    s.poller.stop();
}

/// dedup survives a restart: a new poller over the same state never re-fires, and still fires what is new
#[rt::test]
async fn dedup_survives_a_restart() {
    let first = setup(wf(push(&["main"])));
    let remote = first.remote.clone();
    first.poller.start().await;
    first.run(5 * S).await;
    remote.push("main", "b");
    first.run(60 * S).await;
    assert_eq!(first.fired(), 1);
    first.poller.stop();

    let opts =
        Opts { remote: Some(remote.clone()), state: Some(first.state.clone()), clock: Some(first.clock.clone()), ..Default::default() };
    let second = setup_with(wf(push(&["main"])), opts);
    second.poller.start().await;
    second.run(5 * S).await;
    assert_eq!(second.fired(), 0);

    // Even with `seen` lost, the fired ring still dedups the same push.
    let written = second.state.update(|draft| {
        draft.git["wf:g"].seen = IndexMap::from([("refs/heads/main".to_owned(), sha("a"))]);
        Ok(())
    });
    written.await.unwrap();
    second.run(60 * S).await;
    assert_eq!(second.fired(), 0);
    remote.push("main", "c");
    second.run(60 * S).await;
    let fired: Vec<_> = second.payloads().into_iter().map(|p| (p.previous_sha, p.sha)).collect();
    assert_eq!(fired, [(Some(sha("b")), sha("c"))]);
    second.poller.stop();
}

/// a changed filter or repo re-baselines; a disabled or deleted trigger is pruned
#[rt::test]
async fn edits_re_baseline_and_prune() {
    let s = setup(wf(push(&["main"])));
    s.remote.heads.replace(heads(&[("main", "a"), ("dev", "d")]));
    s.poller.start().await;
    s.run(5 * S).await;
    let put = async |workflow: Rc<Workflow>| {
        s.host.put(workflow);
        s.poller.idle().await;
    };
    put(workflow("wf", vec![git_trigger("g", push(&["dev"]))], None)).await;
    assert!(!s.cursor().baselined);
    s.remote.push("dev", "e");
    s.run(5 * S).await;
    assert_eq!(s.fired(), 0, "the first poll after the change only baselines");
    s.remote.push("dev", "f");
    s.run(60 * S).await;
    assert_eq!(branches(&s), ["dev"]);

    put(workflow("wf", vec![git_trigger_on("g", push(&["dev"]), url_repo("https://github.com/acme/other"))], None)).await;
    assert_eq!(s.cursor().repo_key, "github.com/acme/other|anonymous");
    assert!(!s.cursor().baselined);

    put(workflow("wf", vec![git_trigger("g", push(&["dev"]))], json!({ "enabled": false }))).await;
    assert!(s.state.get().git.is_empty());
    assert_eq!(s.poller.trigger_state("wf", "g"), None);
    s.run(10 * 60 * S).await;
    let calls = s.remote.ls_count();
    s.run(10 * 60 * S).await;
    assert_eq!(s.remote.ls_count(), calls, "no repo left to poll");
    s.poller.stop();
}

/// two triggers on one repo share one poller (one ls-remote per poll); another account is another poller
#[rt::test]
async fn one_poller_per_repo_and_account() {
    let other_account = json!({ "kind": "url", "url": URL, "accountId": "acc2" });
    let s = setup(vec![
        workflow("a", vec![git_trigger("g", push(&["main"]))], None),
        workflow("b", vec![git_trigger_on("g", push(&["*"]), url_repo("git@github.com:Acme/App.git"))], None),
        workflow("c", vec![git_trigger_on("g", push(&["main"]), other_account)], None),
    ]);
    s.poller.start().await;
    s.run(5 * S).await;
    let mut accounts: Vec<_> = s.remote.ls_calls.borrow().iter().map(|call| call.account_id.clone()).collect();
    accounts.sort();
    assert_eq!(accounts, [None, Some("acc2".into())]);
    s.remote.push("main", "b");
    s.run(60 * S).await;
    assert_eq!(s.remote.ls_count(), 4);
    let mut fired: Vec<_> = s.host.fired().into_iter().map(|request| request.workflow_id).collect();
    fired.sort();
    assert_eq!(fired, ["a", "b", "c"]);
    s.poller.stop();
}

/// failures back off exponentially to 15 min, show on the trigger, honour Retry-After and never fire
#[rt::test]
async fn failures_back_off() {
    let s = setup(wf(push(&["main"])));
    let next_poll = async |ms: i64| {
        let count = s.remote.ls_count();
        s.run(ms - 1).await;
        assert_eq!(s.remote.ls_count(), count, "no outgoing request before the retry deadline");
        s.run(1).await;
        assert_eq!(s.remote.ls_count(), count + 1);
    };
    let failing = || s.trigger("wf", "g").last_error.is_some_and(|error| !error.is_empty());
    s.poller.start().await;
    s.run(5 * S).await;
    let rejected = GitRemoteError::new(400, "git ls-remote: authentication was rejected. fatal: …", GitRemoteErrorKind::Auth);
    s.remote.ls_error.replace(Some(rejected.into()));
    s.remote.push("main", "b");
    s.run(60 * S).await;
    assert!(failing());
    assert_eq!(s.trigger("wf", "g").failures, 1);
    next_poll(120 * S).await;
    assert_eq!(s.cursor().failures, 2);
    next_poll(240 * S).await;
    next_poll(480 * S).await;
    assert_eq!(s.fired(), 0);

    let limited = GitRemoteError::new(429, "rate limit exceeded", GitRemoteErrorKind::RateLimited);
    let limited = limited.with_http_status(403).with_retry_after_ms((40 * 60 * S) as f64);
    s.remote.ls_error.replace(Some(limited.into()));
    next_poll(15 * 60 * S).await;
    assert!(failing());

    s.remote.ls_error.replace(None);
    next_poll(40 * 60 * S).await;
    assert_eq!(s.trigger("wf", "g").last_error, None);
    assert_eq!(s.trigger("wf", "g").failures, 0);
    let shas: Vec<_> = s.payloads().into_iter().map(|p| p.sha).collect();
    assert_eq!(shas, [sha("b")], "the push missed while failing fires once it recovers");
    s.poller.stop();
}

/// a PR listing without the scope says which scope is missing; push triggers on the same repo keep polling
#[rt::test]
async fn a_missing_scope_is_named() {
    let pr = json!({ "kind": "pull_request", "actions": ["opened"] });
    let s = setup(vec![workflow("wf", vec![git_trigger("pr", pr), git_trigger("push", push(&["main"]))], None)]);
    let message = "Bitbucket Cloud: the token lacks read:pullrequest:bitbucket (…)";
    s.remote.pr_error.replace(Some(GitRemoteError::new(400, message, GitRemoteErrorKind::MissingScope).with_http_status(403).into()));
    s.poller.start().await;
    s.run(5 * S).await;
    assert!(s.trigger("wf", "pr").last_error.unwrap_or_default().contains("read:pullrequest"));
    assert_eq!(s.trigger("wf", "push").last_error, None);
    assert!(s.trigger("wf", "push").baselined);
    s.poller.stop();
}

/// an unresolvable repository shows why and polls nothing; stop() leaves no timer
#[rt::test]
async fn an_unresolvable_repository_shows_why() {
    let s = setup(vec![
        workflow("wf", vec![git_trigger_on("g", push(&["main"]), json!({ "kind": "project" }))], None),
        workflow("bad", vec![git_trigger_on("g", push(&["main"]), url_repo("file:///etc"))], None),
    ]);
    s.poller.start().await;
    s.run(60 * S).await;
    let has_error = |workflow: &str| s.trigger(workflow, "g").last_error.is_some_and(|error| !error.is_empty());
    assert!(has_error("wf"), "a missing project remote is reported on its trigger");
    assert!(has_error("bad"), "an unsupported URL is reported on its trigger");
    assert_eq!(s.remote.ls_count(), 0);
    s.poller.stop();
}

/// stop() mid-poll commits and fires nothing
#[rt::test]
async fn stop_mid_poll_commits_nothing() {
    let s = setup(wf(push(&["main"])));
    s.poller.start().await;
    s.run(5 * S).await;
    s.remote.push("main", "b");
    let gate = Deferred::new();
    s.remote.gate.replace(Some(gate.promise()));
    s.clock.advance_sync(60 * S);
    s.poller.stop();
    gate.resolve(());
    s.poller.idle().await;
    assert_eq!(s.fired(), 0);
    assert_eq!(s.cursor().seen["refs/heads/main"], sha("a"));
}

/// a token typed as the URL's user never reaches the poll, the payload or the error text
#[rt::test]
async fn a_token_in_the_url_never_leaks() {
    let token_url = "https://ghp_secret123@github.com/acme/app.git";
    let s = setup(vec![workflow("wf", vec![git_trigger_on("g", push(&["main"]), url_repo(token_url))], None)]);
    s.poller.start().await;
    s.run(5 * S).await;
    s.remote.push("main", "b");
    s.run(60 * S).await;
    assert_eq!(s.fired(), 1);
    assert_eq!(s.payloads()[0].repo.url, "https://github.com/acme/app.git");
    assert!(s.remote.ls_calls.borrow().iter().all(|call| !call.url.contains("ghp_secret123")));
    assert!(!format!("{:?}", s.host.fired()).contains("ghp_secret123"));
    let failure = format!("fatal: unable to access '{token_url}/': The requested URL returned error: 500");
    s.remote.ls_error.replace(Some(Error::new(failure)));
    s.run(60 * S).await;
    let error = s.trigger("wf", "g").last_error.unwrap();
    assert!(!error.is_empty());
    assert!(!error.contains("ghp_secret123"));
    s.poller.stop();
}

/// Each committed state's ETag, and what its cursor holds of PR #2.
type Snapshots = Rc<RefCell<Vec<(Option<String>, Option<String>)>>>;

struct RecordingState {
    store: Rc<WorkflowStateStore>,
    snapshots: Snapshots,
}
impl GitPollerState for RecordingState {
    fn get(&self) -> WorkflowStateFile {
        self.store.get()
    }
    fn update(&self, mutator: StateMutator) -> Promise<Result<()>> {
        self.store.update(|draft| {
            mutator(draft)?;
            let etag = draft.etags.values().next().map(|cached| cached.etag.clone());
            let seen = draft.git.get("wf:g").and_then(|cursor| cursor.seen.get("pr:2").cloned());
            self.snapshots.borrow_mut().push((etag, seen));
            Ok(())
        })
    }
}

/// ETags: a new ETag is written in the same state update as the cursors that judged its page
#[rt::test]
async fn an_etag_is_written_with_the_cursors_that_judged_its_page() {
    let state = Rc::new(memory_state());
    let snapshots = Snapshots::default();
    let recording = Rc::new(RecordingState { store: (**state).clone(), snapshots: snapshots.clone() });
    let opts = Opts { state: Some(state), poller_state: Some(recording), ..Default::default() };
    let s = setup_with(wf(json!({ "kind": "pull_request", "actions": ["opened"] })), opts);
    s.remote.pr_etag.replace(Some("W/\"1\"".into()));
    s.remote.prs.replace(vec![pull(1, Open, &sha("a"))]);
    s.poller.start().await;
    s.run(5 * S).await;
    s.remote.pr_etag.replace(Some("W/\"2\"".into()));
    s.remote.prs.replace(vec![pull(2, Open, &sha("b")), pull(1, Open, &sha("a"))]);
    s.run(120 * S).await;
    assert_eq!(s.fired(), 1);
    // No committed state ever pairs the new ETag with a cursor that has not seen PR #2.
    let snapshots = snapshots.borrow();
    assert!(snapshots.iter().all(|(etag, seen)| etag.as_deref() != Some("W/\"2\"") || seen.is_some()), "{snapshots:?}");
    s.poller.stop();
}

/// the pulls poll names the PRs its triggers last saw open (so a DC listing can look them up)
#[rt::test]
async fn the_pulls_poll_names_the_open_prs() {
    let s = setup(wf(json!({ "kind": "pull_request", "actions": ["merged"] })));
    s.remote.prs.replace(vec![pull(4, Open, &sha("a")), pull(2, Merged, &sha("b")), pull(9, Open, &sha("c"))]);
    s.poller.start().await;
    s.run(5 * S).await;
    s.run(120 * S).await;
    // Highest first.
    assert_eq!(*s.remote.known_open_calls.borrow(), [None, Some(vec![9, 4])]);
    s.poller.stop();
}

/// pull_request: an abbreviated head (Bitbucket Cloud) is completed from the branch heads before it fires
#[rt::test]
async fn an_abbreviated_head_is_completed_before_it_fires() {
    let full = format!("fedcba987654{}", "0".repeat(28));
    let s = setup(bitbucket_wf());
    s.remote.prs.replace(vec![pull(7, Open, "0123456789ab")]);
    s.poller.start().await;
    s.run(30 * S).await;
    assert_eq!(s.remote.ls_count(), 0, "nothing to complete, nothing read");
    let fork = PullRequestInfo { head: "fork-branch".into(), ..pull(8, Open, "0123456789ab") };
    s.remote.prs.replace(vec![pull(7, Open, "fedcba987654"), fork]);
    s.remote.push("main", "a");
    s.remote.heads.borrow_mut().insert("feature/7".into(), full.clone());
    s.run(180 * S).await;
    let fired: Vec<_> = s.payloads().into_iter().map(|p| (p.pr.clone().unwrap().number, p.sha, p.pr.unwrap().head_sha)).collect();
    assert_eq!(fired, [(7, full.clone(), full)]);
    let call = LsCall { account_id: Some("acc1".into()), url: BB_URL.into(), default_branch: Some(false) };
    assert_eq!(*s.remote.ls_calls.borrow(), [call]);
    s.poller.stop();
}

/// `[level, message, meta]` of every line.
#[derive(Default)]
struct RecordingLogger(RefCell<Vec<Value>>);
impl WorkflowLogger for RecordingLogger {
    fn debug(&self, msg: &str, meta: Value) {
        self.0.borrow_mut().push(json!(["debug", msg, meta]));
    }
    fn info(&self, msg: &str, meta: Value) {
        self.0.borrow_mut().push(json!(["info", msg, meta]));
    }
    fn warn(&self, msg: &str, meta: Value) {
        self.0.borrow_mut().push(json!(["warn", msg, meta]));
    }
    fn error(&self, msg: &str, meta: Value) {
        self.0.borrow_mut().push(json!(["error", msg, meta]));
    }
}

/// Not in the TS suite: a failed poll's reason, on the trigger's card and in the log, is `describePollError`'s, cut in UTF-16 units.
#[rt::test]
async fn a_failed_poll_names_its_reason() {
    use GitRemoteErrorKind::{Auth, MissingScope, NotFound, RateLimited, Timeout};
    let of_kind = |message: &str, kind| Error::from(GitRemoteError::new(400, message, kind));
    let cases = [
        (of_kind("x", Auth), "auth rejected".to_owned()),
        (of_kind("the token lacks READ:repository:bitbucket", MissingScope), "missing scope READ:repository".into()),
        (of_kind("no idea", MissingScope), "missing scope".into()),
        (of_kind("x", RateLimited), "rate limited".into()),
        (of_kind("x", NotFound), "repository not found".into()),
        (of_kind("x", Timeout), "timed out".into()),
        (Error::new("  fatal:\n\t no\u{a0}route  "), "fatal: no route".into()),
        (Error::new(" \n "), "poll failed".into()),
        (Error::new("😀".repeat(150)), "😀".repeat(150)),
        (Error::new(format!("a{}", "😀".repeat(150))), format!("a{}…", "😀".repeat(149))),
    ];
    for (error, reason) in cases {
        let logger = Rc::new(RecordingLogger::default());
        let s = setup_with(wf(push(&["main"])), Opts { logger: Some(logger.clone()), ..Default::default() });
        s.remote.ls_error.replace(Some(error));
        s.poller.start().await;
        s.run(5 * S).await;
        assert_eq!(s.trigger("wf", "g").last_error.as_ref(), Some(&reason));
        let meta = json!({ "repo": "acme/app", "channel": "refs", "error": reason });
        assert_eq!(*logger.0.borrow(), [json!(["warn", "workflow git trigger: poll failed", meta])]);
        s.poller.stop();
    }
}

/// Applies every change, and says that none was written.
struct UnwritableState(Rc<WorkflowStateStore>);
impl GitPollerState for UnwritableState {
    fn get(&self) -> WorkflowStateFile {
        self.0.get()
    }
    fn update(&self, mutator: StateMutator) -> Promise<Result<()>> {
        self.0.update(mutator).detach();
        Promise::resolved(Err(Error::new("disk full")))
    }
}

/// Not in the TS suite: a poll that cannot be persisted is logged and fires all the same, once.
#[rt::test]
async fn an_unwritten_poll_still_fires_once() {
    let state = Rc::new(memory_state());
    let logger = Rc::new(RecordingLogger::default());
    let unwritable = Rc::new(UnwritableState((**state).clone()));
    let opts = Opts { state: Some(state), poller_state: Some(unwritable), logger: Some(logger.clone()), ..Default::default() };
    let s = setup_with(wf(push(&["main"])), opts);
    s.poller.start().await;
    s.run(5 * S).await;
    s.remote.push("main", "b");
    s.run(120 * S).await;
    assert_eq!(branches(&s), ["main"]);
    let message = "workflow git trigger: could not persist a poll (firing anyway; memory dedups)";
    let line = json!(["error", message, { "repo": "acme/app", "error": "disk full" }]);
    assert_eq!(*logger.0.borrow(), [line.clone(), line.clone(), line]);
    s.poller.stop();
}
