use super::super::fake_github::{FakeGithub, FakeGithubOptions, FakeRepoFile, NewFakeRun};
use super::super::workflow_template::{
    BLACKSMITH_DEVICE_CACHE_WORKFLOW_FILE, BLACKSMITH_DEVICE_CACHE_WORKFLOW_PATH, BLACKSMITH_WORKFLOW_FILE, BLACKSMITH_WORKFLOW_PATH, BlacksmithOs,
    BlacksmithPrepare, BlacksmithTailscale, blacksmith_workflow_template,
};
use super::*;
use rt::fetch::{FetchOverrideGuard, override_fetch};
use std::rc::Rc;

const TOKEN: &str = "ghp_TESTTOKEN0123456789";
const REPO: &str = "Org/orquester-macos-boxes";

/// The fake GitHub behind this thread's `fetch`, and the options every call gets.
struct World {
    github: Rc<FakeGithub>,
    options: GithubCallOptions,
    _fetch: FetchOverrideGuard,
}
fn world() -> World {
    let github = FakeGithub::new(FakeGithubOptions::new(TOKEN));
    let options = GithubCallOptions { signal: AbortSignal::never(), token: TOKEN.into(), api_url: None };
    World { _fetch: override_fetch(github.fetch()), github, options }
}
impl World {
    async fn repo(&self) -> ControlRepo {
        ensure_control_repo("Org", &self.options, None).await.unwrap()
    }
    fn file(&self, path: &str) -> String {
        self.github.repos.borrow()[REPO].files[path].content.clone()
    }
    fn set_file(&self, path: &str, content: &str, sha: &str) {
        let file = FakeRepoFile { content: content.into(), sha: sha.into() };
        self.github.repos.borrow_mut()[REPO].files.insert(path.into(), file);
    }
    /// The files written so far, in order.
    fn puts(&self) -> Vec<String> {
        let calls = self.github.calls.borrow();
        let puts = calls.iter().filter(|call| call.method == "PUT");
        puts.map(|call| rt::re!(r"^.*\/contents\/").replace(&call.path, "").to_string()).collect()
    }
}

fn mock_clock() {
    rt::time::mock_now(rt::date::parse_ms("2026-10-20T12:00:00Z").unwrap());
}
fn inputs() -> BlacksmithWorkflowInputs {
    BlacksmithWorkflowInputs {
        box_id: "box-0123456789ab".into(),
        lifetime_minutes: "60".into(),
        daemon_url: "https://orq.example.com".into(),
        runner: "blacksmith-6vcpu-macos-26".into(),
        os: BlacksmithOs::Macos,
        prepare: BlacksmithPrepare::None,
    }
}
fn box_run(repo: &ControlRepo, inputs: BlacksmithWorkflowInputs) -> DispatchBoxRunRequest {
    DispatchBoxRunRequest { repository: repo.repository.clone(), workflow_file: BLACKSMITH_WORKFLOW_FILE.into(), ref_: "main".into(), inputs }
}
fn sent(inputs: &BlacksmithWorkflowInputs) -> IndexMap<String, String> {
    json::from_value(json::to_value(inputs)).unwrap()
}
fn plain() -> BlacksmithWorkflowOptions {
    BlacksmithWorkflowOptions::default()
}
fn with_tailscale() -> BlacksmithWorkflowOptions {
    let tailscale = BlacksmithTailscale { oauth_client_id: "kClient123".into(), audience: "api.tailscale.com/kClient123".into() };
    BlacksmithWorkflowOptions { tailscale: Some(tailscale), ..plain() }
}
fn dispatch_inputs(content: &str) -> Value {
    yaml_js::parse(content, &yaml_js::Options::default()).unwrap().to_json()["on"]["workflow_dispatch"]["inputs"].clone()
}

/// ensureControlRepo and ensureWorkflowFile are idempotent and update a changed template
#[rt::test]
async fn ensuring_the_repo_and_the_file_is_idempotent() {
    let w = world();
    let repo = w.repo().await;
    let expected = ControlRepo {
        repository: REPO.into(),
        default_branch: "main".into(),
        html_url: "https://github.com/Org/orquester-macos-boxes".into(),
        created: true,
    };
    assert_eq!(repo, expected);
    assert!(w.github.repos.borrow()[REPO].private);
    assert!(!w.repo().await.created);

    let template = blacksmith_workflow_template(&plain()).unwrap();
    let ensure = async |content: &str| ensure_workflow_file(&repo, BLACKSMITH_WORKFLOW_PATH, content, &w.options, None).await.unwrap();
    assert!(ensure(&template).await.changed);
    assert!(!ensure(&template).await.changed);
    let updated = blacksmith_workflow_template(&with_tailscale()).unwrap();
    assert!(ensure(&updated).await.changed);
    assert_eq!(w.file(BLACKSMITH_WORKFLOW_PATH), updated);

    w.github.repos.borrow_mut()[REPO].private = false;
    let error = ensure_control_repo("Org", &w.options, None).await.unwrap_err();
    assert!(error.message().contains("is public"), "{error}");
}

/// ensureControlWorkflows commits both workflows, then only the ones whose content hash changed
#[rt::test]
async fn ensure_control_workflows_commits_what_changed() {
    let w = world();
    let repo = w.repo().await;
    let ensure = async |template: &BlacksmithWorkflowOptions| ensure_control_workflows(&repo, template, &w.options).await.unwrap().changed;

    assert_eq!(ensure(&plain()).await, [BLACKSMITH_WORKFLOW_PATH, BLACKSMITH_DEVICE_CACHE_WORKFLOW_PATH]);
    let committed = dispatch_inputs(&w.file(BLACKSMITH_WORKFLOW_PATH));
    assert_eq!(committed["os"]["options"], json!(["macos", "linux"]));
    assert_eq!(committed["prepare"]["options"], json!(["none", "devices"]));
    assert!(dispatch_inputs(&w.file(BLACKSMITH_DEVICE_CACHE_WORKFLOW_PATH))["request_id"].is_object());

    // Unchanged: two reads, no write.
    let before = w.puts().len();
    assert!(ensure(&plain()).await.is_empty());
    assert_eq!(w.puts().len(), before);

    // An org set up by an older build (an old box workflow): only that file is re-committed.
    w.set_file(BLACKSMITH_WORKFLOW_PATH, "name: Orquester box\n# an older template\n", "old-blob");
    let writes = w.puts().len();
    assert_eq!(ensure(&plain()).await, [BLACKSMITH_WORKFLOW_PATH]);
    assert_eq!(w.puts()[writes..], [BLACKSMITH_WORKFLOW_PATH]);
    assert_eq!(dispatch_inputs(&w.file(BLACKSMITH_WORKFLOW_PATH))["os"]["default"], "macos");

    // Options are part of the content: the Tailscale join changes only the box workflow.
    assert_eq!(ensure(&with_tailscale()).await, [BLACKSMITH_WORKFLOW_PATH]);
}

/// ensureWorkflowFile trusts a matching blob sha without decoding the content
#[rt::test]
async fn a_matching_blob_sha_is_trusted() {
    let w = world();
    let repo = w.repo().await;
    // Independent Git object IDs (`git hash-object --stdin`), including UTF-8 byte length.
    for (content, sha) in [
        ("hello\n", "ce013625030ba8dba906f756967f9e9ca394464a"),
        ("", "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391"),
        ("é\n", "c6003325155f475bd7c87731607525dce73be9cf"),
    ] {
        w.set_file(BLACKSMITH_WORKFLOW_PATH, "not decoded", sha);
        let result = ensure_workflow_file(&repo, BLACKSMITH_WORKFLOW_PATH, content, &w.options, None).await.unwrap();
        assert_eq!(result, WorkflowFileResult { changed: false, commit_sha: None });
    }
}

/// dispatchWorkflowRun starts a device-cache run and finds it by name when GitHub answers 204
#[rt::test(paused)]
async fn a_device_cache_run_is_found_by_its_name() {
    mock_clock();
    let w = world();
    let repo = w.repo().await;
    ensure_control_workflows(&repo, &plain(), &w.options).await.unwrap();
    w.github.dispatch_no_details.set(true);
    let id = "6f1c1d1e-4a1b-4c7d-9e2f-0a1b2c3d4e5f";
    let inputs = [("request_id", id), ("os", "linux"), ("runner", "blacksmith-8vcpu-ubuntu-2404")];
    let inputs = IndexMap::from(inputs.map(|(key, value)| (key.to_owned(), value.to_owned())));
    let request = DispatchWorkflowRunRequest {
        repository: repo.repository.clone(),
        workflow_file: BLACKSMITH_DEVICE_CACHE_WORKFLOW_FILE.into(),
        ref_: "main".into(),
        inputs: inputs.clone(),
        run_name: format!("orq-cache-linux-{id}"),
    };
    let found = dispatch_workflow_run(request, &w.options, None).await.unwrap();
    let run = w.github.runs.borrow()[&found.run_id].borrow().clone();
    assert_eq!(run.workflow_file, BLACKSMITH_DEVICE_CACHE_WORKFLOW_FILE);
    assert_eq!(run.inputs, inputs);
}

/// a dispatch with inputs the committed workflow does not declare is retried until the deadline
#[rt::test(paused)]
async fn undeclared_inputs_are_retried_until_the_deadline() {
    mock_clock();
    let w = world();
    let repo = w.repo().await;
    // An older box workflow without the os/prepare inputs: GitHub refuses the dispatch (422).
    let old = "name: Old box\non:\n  workflow_dispatch:\n    inputs:\n      box_id: {}\n      lifetime_minutes: {}\n      daemon_url: {}\n      runner: {}\n";
    ensure_workflow_file(&repo, BLACKSMITH_WORKFLOW_PATH, old, &w.options, None).await.unwrap();
    let error = dispatch_box_run(box_run(&repo, inputs()), &w.options, Some(10_000)).await.unwrap_err();
    assert!(error.message().contains("does not accept dispatches"), "{error}");
    assert_eq!(w.github.runs.borrow().len(), 0);
}

/// waitWorkflowReady and dispatchBoxRun retry until GitHub has indexed the workflow
#[rt::test(paused)]
async fn an_unindexed_workflow_is_retried() {
    mock_clock();
    let w = world();
    let repo = w.repo().await;
    let template = blacksmith_workflow_template(&plain()).unwrap();
    ensure_workflow_file(&repo, BLACKSMITH_WORKFLOW_PATH, &template, &w.options, None).await.unwrap();
    w.github.workflow_get_404s.set(2);
    let ready = wait_workflow_ready(&repo.repository, BLACKSMITH_WORKFLOW_FILE, &w.options, None).await.unwrap();
    assert_eq!(ready.state, "active");

    w.github.dispatch_404s.set(1);
    w.github.dispatch_422s.set(1);
    let dispatched = dispatch_box_run(box_run(&repo, inputs()), &w.options, None).await.unwrap();
    let run = w.github.runs.borrow()[&dispatched.run_id].borrow().clone();
    assert_eq!(run.display_title, "orq-box-0123456789ab");
    assert_eq!(run.inputs, sent(&inputs()));
    let calls = w.github.calls.borrow();
    let dispatches: Vec<_> = calls.iter().filter(|call| call.path.ends_with("/dispatches")).collect();
    assert_eq!(dispatches.len(), 3);
    assert_eq!(dispatches[2].body.as_ref().unwrap()["return_run_details"], true);
}

/// dispatchBoxRun fails at once on a real input error and finds the run when GitHub answers 204
#[rt::test(paused)]
async fn a_real_input_error_fails_at_once() {
    mock_clock();
    let w = world();
    let repo = w.repo().await;
    let wrong = BlacksmithWorkflowInputs { runner: "ubuntu-latest".into(), ..inputs() };
    // Not driven in TS: a wait here would never end, so no time may pass.
    let started = rt::time::now_ms();
    let error = dispatch_box_run(box_run(&repo, wrong), &w.options, None).await.unwrap_err();
    assert!(error.message().contains("not in the list of allowed values"), "{error}");
    assert_eq!(rt::time::now_ms(), started);
    assert_eq!(w.github.runs.borrow().len(), 0);

    w.github.dispatch_no_details.set(true);
    let found = dispatch_box_run(box_run(&repo, inputs()), &w.options, None).await.unwrap();
    assert_eq!(w.github.runs.borrow()[&found.run_id].borrow().display_title, "orq-box-0123456789ab");
}

/// runs: get, list since, cancel and force-cancel
#[rt::test]
async fn runs_get_list_cancel_and_force_cancel() {
    let w = world();
    let repo = w.repo().await.repository;
    let old = NewFakeRun { display_title: "orq-box-old000000000".into(), created_at: Some("2026-10-01T00:00:00Z".into()), ..Default::default() };
    let old = w.github.add_run(old).borrow().id;
    let live = NewFakeRun { display_title: "orq-box-live00000000".into(), cancellable: Some(false), ..Default::default() };
    let live = w.github.add_run(live).borrow().id;
    let since = Date::from_ms(rt::time::now_ms() - 3_600_000);
    let recent = list_recent_runs(&repo, BLACKSMITH_WORKFLOW_FILE, &w.options, since).await.unwrap();
    assert_eq!(recent.iter().map(|run| run.id).collect::<Vec<_>>(), [live]);
    assert!(old < live);

    assert!(cancel_run(&repo, live, &w.options).await.unwrap());
    assert_eq!(get_run(&repo, live, &w.options).await.unwrap().unwrap().status, "in_progress", "this cancel did not land");
    assert!(force_cancel_run(&repo, live, &w.options).await.unwrap());
    let done = get_run(&repo, live, &w.options).await.unwrap().unwrap();
    assert_eq!((done.status.as_str(), done.conclusion.as_deref()), ("completed", Some("cancelled")));
    assert!(!cancel_run(&repo, live, &w.options).await.unwrap(), "a completed run answers 409");
    assert_eq!(get_run(&repo, 12345, &w.options).await.unwrap(), None);
}
