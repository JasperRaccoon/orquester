//! Port of apps/daemon/src/workflows/triggers/repo-resolve.test.ts
use super::*;
use crate::workflows::triggers::git_poller::{GitPollerDeps, GitRemoteReader, create_git_poller, mock_poll_random};
use crate::workflows::triggers::test_support::{advance, fake_host, memory_state, node, silent_logger, workflow};
use indexmap::IndexMap;
use orq_api_5::api_pkg::WorkflowNodeType;
use orq_providers_1::providers::types::{ConditionalListOptions, ConditionalPage, PullRequestInfo, ReleaseInfo};
use orq_root_3::workflows::git_remote::LsRemoteResult;
use orq_root_6::accounts::LsRemoteOptions;
use orq_workflows_testing_1::workflows::testing::fakes::ManualClock;
use rt::json::{self, Value};
use serde_json::json;
use std::cell::RefCell;

const WS: &str = "/app/workspaces";

/// cwd → its `origin`.
type Remotes = Rc<RefCell<IndexMap<String, String>>>;

struct FakeGit(Remotes);
#[async_trait(?Send)]
impl RepoGit for FakeGit {
    async fn remote_url(&self, cwd: &str) -> Result<Option<String>> {
        Ok(self.0.borrow().get(cwd).cloned())
    }
}

/// `remotes` by project under [`WS`]; `accounts` by workspace.
fn resolver_of(remotes: Remotes, accounts: &[(&str, Option<&str>)]) -> ResolveRepo {
    let accounts: IndexMap<String, Option<String>> = accounts.iter().map(|(name, id)| (name.to_string(), id.map(str::to_owned))).collect();
    create_repo_resolver(RepoResolverDeps {
        workspaces_dir: Rc::new(|| WS.into()),
        git: Rc::new(FakeGit(remotes)),
        read_workspace_meta: Rc::new(move |name| {
            let meta = accounts.get(&name).map(|id| WorkspaceMeta { git_account_id: id.clone(), ..Default::default() });
            Box::pin(async move { Ok(meta) })
        }),
    })
}

fn resolver(remotes: &[(&str, &str)], accounts: &[(&str, Option<&str>)]) -> ResolveRepo {
    let remotes = remotes.iter().map(|(project, url)| (format!("{WS}/{project}"), url.to_string())).collect();
    resolver_of(Rc::new(RefCell::new(remotes)), accounts)
}

fn repo(value: Value) -> GitRepoRef {
    json::from_value(value).unwrap()
}

fn existing(id: &str, project_path: &str) -> Rc<Workflow> {
    workflow(id, vec![], json!({ "project": { "kind": "existing", "projectPath": project_path } }))
}

fn found(url: &str, account_id: Option<&str>) -> Option<ResolvedRepo> {
    Some(ResolvedRepo { url: url.into(), account_id: account_id.map(str::to_owned) })
}

/// project repositories reject paths outside the workspace project layout
#[rt::test]
async fn project_repositories_reject_paths_outside_the_workspace_layout() {
    struct AnyGit;
    #[async_trait(?Send)]
    impl RepoGit for AnyGit {
        async fn remote_url(&self, _cwd: &str) -> Result<Option<String>> {
            Ok(Some("https://github.com/o/r".into()))
        }
    }
    let resolve = create_repo_resolver(RepoResolverDeps {
        workspaces_dir: Rc::new(|| WS.into()),
        git: Rc::new(AnyGit),
        read_workspace_meta: Rc::new(|_| {
            Box::pin(async { Ok(Some(WorkspaceMeta { git_account_id: Some("team-account".into()), ..Default::default() })) })
        }),
    });
    for path in [format!("{WS}/team"), format!("{WS}/team/app/sub"), "/elsewhere/team/app".into(), format!("{WS}/../x/y")] {
        assert_eq!(resolve(existing("wf", &path), repo(json!({ "kind": "project" }))).await.unwrap(), None, "{path}");
    }
}

/// repo kind url: as given, with its account or none
#[rt::test]
async fn repo_kind_url() {
    let resolve = resolver(&[], &[]);
    let wf = workflow("wf", vec![], None);
    let spaced = repo(json!({ "kind": "url", "url": " https://github.com/o/r " }));
    assert_eq!(resolve(wf.clone(), spaced).await.unwrap(), found("https://github.com/o/r", None));
    let with_account = repo(json!({ "kind": "url", "url": "git@github.com:o/r.git", "accountId": "acc1" }));
    assert_eq!(resolve(wf, with_account).await.unwrap(), found("git@github.com:o/r.git", Some("acc1")));
}

/// repo kind project: an existing project's origin + its workspace's account
#[rt::test]
async fn repo_kind_project_of_an_existing_project() {
    let resolve = resolver(
        &[("team/app", "https://github.com/o/app.git"), ("solo/lib", "git@github.com:o/lib.git")],
        &[("team", Some("acc-team")), ("solo", None)],
    );
    let project = || repo(json!({ "kind": "project" }));
    let app = resolve(existing("a", &format!("{WS}/team/app")), project()).await.unwrap();
    assert_eq!(app, found("https://github.com/o/app.git", Some("acc-team")));
    let lib = resolve(existing("b", &format!("{WS}/solo/lib")), project()).await.unwrap();
    assert_eq!(lib, found("git@github.com:o/lib.git", None));
    // A name that begins with two dots is still below the workspaces root.
    let dotted = resolver(&[("..team/app", "https://github.com/o/app.git")], &[]);
    let app = dotted(existing("e", &format!("{WS}/..team/app")), project()).await.unwrap();
    assert_eq!(app, found("https://github.com/o/app.git", None));
    // No origin, or a path outside the workspaces layout: nothing to watch.
    assert_eq!(resolve(existing("c", &format!("{WS}/team/norigin")), project()).await.unwrap(), None);
    assert_eq!(resolve(existing("d", "/tmp/x/y"), project()).await.unwrap(), None);
}

/// repo kind project on a temp workflow: its clone URL + that workspace's account; an empty temp project has none
#[rt::test]
async fn repo_kind_project_of_a_temp_workflow() {
    let resolve = resolver(&[], &[("team", Some("acc-team"))]);
    let temp =
        |id: &str, source: Value| workflow(id, vec![], json!({ "project": { "kind": "temp", "workspace": "team", "source": source } }));
    let project = || repo(json!({ "kind": "project" }));
    let clone = temp("t", json!({ "kind": "clone", "url": "https://bitbucket.org/o/r.git", "ref": "main" }));
    assert_eq!(resolve(clone, project()).await.unwrap(), found("https://bitbucket.org/o/r.git", Some("acc-team")));
    let empty = temp("e", json!({ "kind": "empty" }));
    assert_eq!(resolve(empty, project()).await.unwrap(), None);
}

#[derive(Default)]
struct CountingRemote {
    ls_calls: RefCell<Vec<Option<String>>>,
}
#[async_trait(?Send)]
impl GitRemoteReader for CountingRemote {
    async fn ls_remote(&self, account_id: Option<&str>, _url: &str, _opts: LsRemoteOptions) -> Result<LsRemoteResult> {
        self.ls_calls.borrow_mut().push(account_id.map(str::to_owned));
        Ok(LsRemoteResult { heads: IndexMap::from([("main".into(), "a".repeat(40))]), ..Default::default() })
    }
    async fn list_pull_requests(&self, _: Option<&str>, _: &str, _: &ConditionalListOptions) -> Result<ConditionalPage<PullRequestInfo>> {
        Ok(ConditionalPage::of(vec![]))
    }
    async fn list_releases(&self, _: Option<&str>, _: &str, _: &ConditionalListOptions) -> Result<ConditionalPage<ReleaseInfo>> {
        Ok(ConditionalPage::of(vec![]))
    }
}

/// a project whose origin appears later is picked up by the periodic re-resolve
#[rt::test]
async fn a_later_origin_is_picked_up_by_the_periodic_re_resolve() {
    let _random = mock_poll_random(|| 0.5);
    let remotes = Remotes::default();
    let clock = ManualClock::starting_at("2026-09-28T10:00:00.000Z");
    let remote = Rc::new(CountingRemote::default());
    let state = memory_state();
    let push = json!({ "repo": { "kind": "project" }, "event": { "kind": "push", "branches": ["main"] } });
    let poller = create_git_poller(GitPollerDeps {
        host: fake_host(vec![workflow(
            "wf",
            vec![node("g", WorkflowNodeType::TriggerGit, push, None)],
            json!({ "project": { "kind": "existing", "projectPath": format!("{WS}/team/app") } }),
        )]),
        state: state.clone(),
        remote: remote.clone(),
        resolve_repo: resolver_of(remotes.clone(), &[("team", Some("acc-team"))]),
        clock: clock.clone(),
        logger: silent_logger(),
    });
    poller.start().await;
    assert!(poller.trigger_state("wf", "g").unwrap().last_error.is_some_and(|error| !error.is_empty()));
    remotes.borrow_mut().insert(format!("{WS}/team/app"), "https://github.com/o/app.git".into());
    advance(&clock, async || poller.idle().await, 5 * 60_000 + 5_000).await;
    assert_eq!(*remote.ls_calls.borrow(), [Some("acc-team".to_owned())]);
    assert!(poller.trigger_state("wf", "g").unwrap().baselined);
    assert_eq!(poller.trigger_state("wf", "g").unwrap().last_error, None);
    poller.stop();
}
