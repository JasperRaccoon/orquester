//! Port of apps/daemon/src/boxes/providers/blacksmith.test.ts
use super::super::vm_providers::vm_test_support::{assert_rejects, assert_same, credentials, refusal};
use super::*;
use indexmap::IndexMap;
use orq_boxes_1::boxes::contracts::BootstrapInput;
use orq_boxes_github_1::boxes::github::fake_github::{FakeGithub, FakeGithubOptions, FakeRepo, FakeRepoFile, FakeRun, NewFakeRun};
use orq_boxes_github_1::boxes::github::workflow_template::{
    BLACKSMITH_DEVICE_CACHE_WORKFLOW_PATH, BLACKSMITH_WORKFLOW_PATH, blacksmith_workflow_template,
};
use orq_boxes_temporary_1::boxes::bootstrap::bootstrap::build_bootstrap;
use rt::abort::AbortSignal;
use rt::fetch::{FetchOverrideGuard, override_fetch};
use serde_json::json;

const TOKEN: &str = "ghp_TESTTOKEN0123456789";
const REPO: &str = "Org/orquester-macos-boxes";

fn account() -> ProviderCredentials {
    credentials(&[("githubToken", TOKEN), ("org", "Org"), ("repo", REPO)])
}
fn call_options() -> ProviderCallOptions {
    ProviderCallOptions { signal: AbortSignal::never() }
}

/// The fake GitHub with a set-up control repo, behind this thread's `fetch`.
struct World {
    github: Rc<FakeGithub>,
    account: ProviderCredentials,
    options: ProviderCallOptions,
    adapter: Rc<dyn BoxProviderAdapter>,
    _fetch: FetchOverrideGuard,
}
fn set_up() -> World {
    let github = FakeGithub::new(FakeGithubOptions::new(TOKEN));
    let content = blacksmith_workflow_template(&BlacksmithWorkflowOptions::default()).unwrap();
    let files = IndexMap::from([(BLACKSMITH_WORKFLOW_PATH.to_owned(), FakeRepoFile { content, sha: "1".repeat(40) })]);
    let repo = FakeRepo { full_name: REPO.into(), private: true, default_branch: "main".into(), files };
    github.repos.borrow_mut().insert(REPO.into(), repo);
    World { _fetch: override_fetch(github.fetch()), github, account: account(), options: call_options(), adapter: blacksmith_adapter() }
}
/// TS's mocked Date and setTimeout; the paused clock runs through the waits on its own (TS `drive`).
fn mock_clock() {
    rt::time::mock_now(rt::date::parse_ms("2026-10-20T12:00:00Z").unwrap());
}
impl World {
    async fn create(&self, request: ProviderCreateRequest) -> Result<ProviderCreateResult> {
        self.adapter.create(&self.account, &request, &self.options).await
    }
    async fn status(&self, ref_: &ProviderInstanceRef) -> Result<ProviderInstanceStatus> {
        self.adapter.status(&self.account, ref_, &self.options).await
    }
    async fn destroy(&self, ref_: &ProviderInstanceRef) -> Result<()> {
        self.adapter.destroy(&self.account, ref_, &self.options).await
    }
    /// The run with this id, as it is now.
    fn run(&self, id: &str) -> FakeRun {
        self.github.runs.borrow()[&id.parse::<i64>().unwrap()].borrow().clone()
    }
    fn run_of(&self, created: &ProviderCreateResult) -> FakeRun {
        self.run(created.ref_["runId"].as_str().unwrap())
    }
    /// A workflow file of the control repo, parsed.
    fn workflow(&self, path: &str) -> Value {
        let content = self.github.repos.borrow()[REPO].files[path].content.clone();
        yaml_js::parse(&content, &yaml_js::Options::default()).unwrap().to_json()
    }
    fn force_cancels(&self) -> usize {
        self.github.calls.borrow().iter().filter(|call| call.path.ends_with("/force-cancel")).count()
    }
}

fn run_ref(id: impl ToString) -> ProviderInstanceRef {
    instance_ref([("repository", Some(REPO.into())), ("runId", Some(id.to_string().into()))])
}

/// The macOS box every create starts from.
fn create_request() -> ProviderCreateRequest {
    let bootstrap = BootstrapInput {
        box_id: "box-0123456789ab".into(),
        daemon_url: "https://orq.example.com:8443".into(),
        bootstrap_token: "obt_unused-for-macos-0123".into(),
        tailscale_auth_key: None,
        container: false,
    };
    ProviderCreateRequest {
        box_id: "box-0123456789ab".into(),
        name: "orq-box-0123456789ab".into(),
        kind: BoxKind::Macos,
        size: "12vcpu".into(),
        region: "blacksmith".into(),
        image: Some("macos-15".into()),
        tags: IndexMap::from([("orquester-box".into(), "box-0123456789ab".into())]),
        bootstrap: build_bootstrap(&bootstrap).unwrap(),
        ssh_public_key: "ssh-ed25519 AAAA".into(),
        windows_password: None,
        lifetime_minutes: Some(120),
        prepare: None,
    }
}
fn linux_request(size: &str, image: Option<&str>) -> ProviderCreateRequest {
    ProviderCreateRequest { kind: BoxKind::Linux, size: size.into(), image: image.map(Into::into), ..create_request() }
}

/// describes macOS M4 sizes, images and the 5-day limit without credential fields
#[rt::test]
async fn describes_macos_sizes_and_images() {
    let adapter = blacksmith_adapter();
    assert_eq!(adapter.id(), BoxProviderId::Blacksmith);
    assert_eq!(adapter.kinds(), [BoxKind::Macos, BoxKind::Linux]);
    assert!(adapter.credential_fields().is_empty());
    assert_eq!(adapter.max_lifetime_minutes(), Some(7200));
    let offers = adapter.offers(&account(), BoxKind::Macos, &call_options()).await.unwrap();
    let sizes: Vec<_> = offers.sizes.iter().map(|size| (size.id.as_str(), size.vcpu, size.hourly_usd)).collect();
    assert_eq!(sizes, [("6vcpu", 6.0, Some(4.8)), ("12vcpu", 12.0, Some(9.6))]);
    let images: Vec<_> = offers.images.iter().map(|image| image.id.as_str()).collect();
    assert_eq!(images, ["macos-26", "macos-15", "macos-27"]);
    assert_eq!(offers.price_source, BoxPriceSource::Table);
    for kind in [BoxKind::Windows, BoxKind::LinuxGpu] {
        assert!(adapter.offers(&account(), kind, &call_options()).await.unwrap().sizes.is_empty());
    }
}

/// describes x64 Linux sizes at $0.004 per 2 vCPU-minute and the Ubuntu 24.04 image
#[rt::test]
async fn describes_linux_sizes() {
    let offers = blacksmith_adapter().offers(&account(), BoxKind::Linux, &call_options()).await.unwrap();
    let sizes: Vec<_> = offers.sizes.iter().map(|size| (size.id.as_str(), size.vcpu, size.ram_gb, size.hourly_usd)).collect();
    assert_eq!(
        sizes,
        [
            ("2vcpu", 2.0, 8.0, Some(0.24)),
            ("4vcpu", 4.0, 16.0, Some(0.48)),
            ("8vcpu", 8.0, 32.0, Some(0.96)),
            ("16vcpu", 16.0, 64.0, Some(1.92)),
            ("32vcpu", 32.0, 128.0, Some(3.84))
        ]
    );
    let images: Vec<_> = offers.images.iter().map(|image| image.id.as_str()).collect();
    assert_eq!(images, ["ubuntu-2404"]);
    let regions: Vec<_> = offers.regions.iter().map(|region| region.id.as_str()).collect();
    assert_eq!(regions, ["blacksmith"]);
}

/// validate checks the account and the control repo without throwing
#[rt::test]
async fn validate_checks_the_account_and_the_repo() {
    let world = set_up();
    let validate = async |credentials: ProviderCredentials| world.adapter.validate(&credentials, &world.options).await;
    assert_eq!(validate(account()).await.unwrap(), Ok(()));
    refusal(validate(credentials(&[])).await);
    let bad = credentials(&[("githubToken", "nope"), ("org", "Org"), ("repo", REPO)]);
    assert_eq!(refusal(validate(bad).await), "GitHub rejected the Git hosting account's token");
    world.github.repos.borrow_mut().clear();
    let missing = refusal(validate(account()).await);
    assert!(missing.contains("does not exist yet"), "{missing}");
}

/// create dispatches a run named orq-<boxId> with only non-secret inputs
#[rt::test(paused)]
async fn create_dispatches_a_named_run() {
    mock_clock();
    let world = set_up();
    let result = world.create(create_request()).await.unwrap();
    let run = world.github.runs.borrow().values().next().unwrap().borrow().clone();
    assert_same(
        &run.inputs,
        json!({
            "box_id": "box-0123456789ab",
            "lifetime_minutes": "120",
            "daemon_url": "https://orq.example.com:8443",
            "runner": "blacksmith-12vcpu-macos-15",
            "os": "macos",
            "prepare": "none"
        }),
    );
    assert_eq!(run.display_title, "orq-box-0123456789ab");
    assert_same(
        &result.ref_,
        json!({
            "repository": REPO,
            "runId": run.id.to_string(),
            "workflowFile": "orquester-box.yml",
            "runner": "blacksmith-12vcpu-macos-15",
            "htmlUrl": format!("https://github.com/x/actions/runs/{}", run.id)
        }),
    );
    assert_eq!(result.hourly_usd, Some(9.6));
    assert_eq!(result.deadline_at.as_deref(), Some("2026-10-20T14:00:00.000Z"));

    let long = ProviderCreateRequest { lifetime_minutes: Some(99_999), image: None, size: "6vcpu".into(), ..create_request() };
    let second = world.run_of(&world.create(long).await.unwrap());
    assert_eq!(second.inputs["lifetime_minutes"], "7200");
    assert_eq!(second.inputs["runner"], "blacksmith-6vcpu-macos-26");

    assert_rejects(world.create(ProviderCreateRequest { size: "huge".into(), ..create_request() }).await, "unknown size");
    let windows = ProviderCreateRequest { kind: BoxKind::Windows, ..create_request() };
    assert_rejects(world.create(windows).await, "macOS and Linux boxes only");
    let linux = ProviderCreateRequest { kind: BoxKind::Linux, ..create_request() };
    assert_rejects(world.create(linux).await, "unknown Linux size 12vcpu");
    // Nothing in the dispatch carries the GitHub token or the bootstrap token.
    let calls = world.github.calls.borrow();
    let dispatches: Vec<String> = calls.iter().filter(|call| call.path.ends_with("/dispatches")).map(|call| format!("{call:?}")).collect();
    assert_eq!(dispatches.len(), 2);
    assert!(dispatches.iter().all(|call| !call.contains(TOKEN) && !call.contains("obt_unused")));
}

/// create rents a Linux box (linux-x64 orq-agent, KVM) and a device host that restores the caches
#[rt::test(paused)]
async fn create_rents_linux_and_device_hosts() {
    mock_clock();
    let world = set_up();
    let linux = world.create(linux_request("16vcpu", None)).await.unwrap();
    assert_same(
        world.run_of(&linux).inputs,
        json!({
            "box_id": "box-0123456789ab",
            "lifetime_minutes": "120",
            "daemon_url": "https://orq.example.com:8443",
            "runner": "blacksmith-16vcpu-ubuntu-2404",
            "os": "linux",
            "prepare": "none"
        }),
    );
    assert_eq!(linux.ref_["runner"], "blacksmith-16vcpu-ubuntu-2404");
    assert_eq!(linux.hourly_usd, Some(1.92));

    let prepare = Some(ProviderPrepare::Devices);
    let host = world.create(ProviderCreateRequest { prepare, ..linux_request("8vcpu", Some("ubuntu-2404")) }).await.unwrap();
    assert_eq!((world.run_of(&host).inputs["prepare"].as_str(), host.hourly_usd), ("devices", Some(0.96)));
    let mac = world.create(ProviderCreateRequest { prepare, ..create_request() }).await.unwrap();
    assert_eq!(world.run_of(&mac).inputs["prepare"], "devices");

    assert_rejects(world.create(linux_request("8vcpu", Some("macos-26"))).await, "unknown Linux image");
    assert_rejects(world.create(ProviderCreateRequest { size: "8vcpu".into(), ..create_request() }).await, "unknown size 8vcpu");
}

/// create re-commits workflows whose content changed before it dispatches (old orgs gain the new inputs)
#[rt::test(paused)]
async fn create_recommits_stale_workflows() {
    mock_clock();
    let world = set_up();
    // Set up by an older build: a box workflow without os/prepare, no device-cache workflow.
    let old = "name: Orquester box\non:\n  workflow_dispatch:\n    inputs:\n      box_id: {}\n      lifetime_minutes: {}\n      daemon_url: {}\n      runner: {}\n";
    let file = FakeRepoFile { content: old.into(), sha: "0".repeat(40) };
    world.github.repos.borrow_mut()[REPO].files.insert(BLACKSMITH_WORKFLOW_PATH.into(), file);
    world.create(linux_request("4vcpu", None)).await.unwrap();
    let inputs = world.workflow(BLACKSMITH_WORKFLOW_PATH)["on"]["workflow_dispatch"]["inputs"].clone();
    assert!(inputs["os"].is_object());
    assert!(inputs["prepare"].is_object());
    assert!(world.workflow(BLACKSMITH_DEVICE_CACHE_WORKFLOW_PATH)["on"]["workflow_dispatch"]["inputs"]["request_id"].is_object());

    // Up to date: no write before the next dispatch.
    let before = world.github.calls.borrow().len();
    world.create(create_request()).await.unwrap();
    assert!(!world.github.calls.borrow()[before..].iter().any(|call| call.method == "PUT" && call.path.contains("/contents/")));

    // The setup's Tailscale join travels in the credentials: the template keeps its step.
    let mut join = account();
    join.insert("tailscaleClientId".into(), "kClient123".into());
    join.insert("tailscaleAudience".into(), "api.tailscale.com/kClient123".into());
    world.adapter.create(&join, &create_request(), &world.options).await.unwrap();
    let joined = world.workflow(BLACKSMITH_WORKFLOW_PATH);
    let mut steps = joined["jobs"].as_object().unwrap().values().flat_map(|job| job["steps"].as_array().unwrap());
    let tailscale = steps.find(|step| step["uses"].as_str().is_some_and(|uses| uses.starts_with("tailscale/github-action@"))).unwrap();
    assert_eq!(tailscale["with"]["oauth-client-id"], "kClient123");
    assert_eq!(tailscale["with"]["audience"], "api.tailscale.com/kClient123");
}

/// dispatchDeviceCacheWarm starts the device-cache workflow; deviceCacheWarmStatus follows it
#[rt::test(paused)]
async fn device_cache_runs_are_started_and_followed() {
    mock_clock();
    let world = set_up();
    let warm = async |os: BlacksmithOs, size: Option<&str>| {
        let request = DeviceCacheWarmRequest { os, size: size.map(Into::into), image: None };
        dispatch_device_cache_warm(&world.account, &request, &world.options).await
    };
    let follow = async |id: &str| device_cache_warm_status(&world.account, id, &world.options).await.unwrap();
    let linux = warm(BlacksmithOs::Linux, None).await.unwrap();
    let run = world.run(&linux.run_id);
    assert_eq!(run.workflow_file, "orquester-device-cache.yml");
    assert_eq!(run.inputs["os"], "linux");
    assert_eq!(run.inputs["runner"], "blacksmith-8vcpu-ubuntu-2404");
    assert!(rt::re!(r"^[0-9a-f-]{36}$").test(&run.inputs["request_id"]));
    assert_eq!(run.display_title, format!("orq-cache-linux-{}", run.inputs["request_id"]));
    assert_eq!(linux.runner, "blacksmith-8vcpu-ubuntu-2404");

    let mac = warm(BlacksmithOs::Macos, Some("12vcpu")).await.unwrap();
    assert_eq!(world.run(&mac.run_id).inputs["runner"], "blacksmith-12vcpu-macos-26");
    assert_rejects(warm(BlacksmithOs::Linux, Some("6vcpu")).await, "unknown Linux size");
    // TS refuses an unknown OS when called; here no request can hold one.
    assert!(rt::json::from_value::<DeviceCacheWarmRequest>(json!({ "os": "windows" })).is_err());

    assert_same(
        follow(&linux.run_id).await,
        json!({
            "runId": linux.run_id,
            "state": "queued",
            "conclusion": null,
            "htmlUrl": format!("https://github.com/x/actions/runs/{}", linux.run_id)
        }),
    );
    let live = world.github.runs.borrow()[&run.id].clone();
    live.borrow_mut().status = "in_progress".into();
    assert_eq!(follow(&linux.run_id).await.state, DeviceCacheWarmState::Running);
    live.borrow_mut().status = "completed".into();
    live.borrow_mut().conclusion = Some("success".into());
    let completed = follow(&linux.run_id).await;
    assert_eq!((completed.state, completed.conclusion.as_deref()), (DeviceCacheWarmState::Completed, Some("success")));
    assert_eq!(follow("1").await.state, DeviceCacheWarmState::Gone);
    // Box listing never shows cache runs.
    assert_same(world.adapter.list_managed(&world.account, &world.options).await.unwrap(), json!([]));
}

/// status follows the run and its job
#[rt::test]
async fn status_follows_the_run_and_its_job() {
    let world = set_up();
    let run = world.github.add_run(NewFakeRun {
        display_title: "orq-box-0123456789ab".into(),
        status: Some("in_progress".into()),
        job_status: Some("queued".into()),
        ..Default::default()
    });
    let ref_ = run_ref(run.borrow().id);
    let pending = status_of(ProviderInstanceState::Pending, Some("Waiting for a Blacksmith macOS runner".into()));
    assert_eq!(world.status(&ref_).await.unwrap(), pending);
    run.borrow_mut().job_status = "in_progress".into();
    assert_eq!(world.status(&ref_).await.unwrap().state, ProviderInstanceState::Running);
    run.borrow_mut().status = "completed".into();
    run.borrow_mut().conclusion = Some("timed_out".into());
    let gone = status_of(ProviderInstanceState::Gone, Some("macOS time limit reached".into()));
    assert_eq!(world.status(&ref_).await.unwrap(), gone);
    assert_eq!(world.status(&run_ref(1)).await.unwrap().state, ProviderInstanceState::Gone);
    assert_rejects(world.status(&instance_ref([])).await, "no workflow run reference");
}

/// destroy cancels, force-cancels a run that does not stop, and is idempotent
#[rt::test(paused)]
async fn destroy_cancels_then_forces() {
    mock_clock();
    let world = set_up();
    let easy = world.github.add_run(NewFakeRun { display_title: "orq-box-easy00000000".into(), ..Default::default() });
    let easy_ref = run_ref(easy.borrow().id);
    world.destroy(&easy_ref).await.unwrap();
    assert_eq!(easy.borrow().conclusion.as_deref(), Some("cancelled"));
    assert_eq!(world.force_cancels(), 0);

    let stuck = NewFakeRun { display_title: "orq-box-stuck0000000".into(), cancellable: Some(false), ..Default::default() };
    let stuck = world.github.add_run(stuck);
    let stuck_ref = run_ref(stuck.borrow().id);
    world.destroy(&stuck_ref).await.unwrap();
    assert_eq!(stuck.borrow().status, "completed");
    assert_eq!(world.force_cancels(), 1);

    // Already gone, or never existed: resolves without calls to cancel.
    let before = world.github.calls.borrow().len();
    world.destroy(&stuck_ref).await.unwrap();
    world.destroy(&run_ref(1)).await.unwrap();
    assert!(!world.github.calls.borrow()[before..].iter().any(|call| call.method == "POST"));
}

/// a run 404 behind a control repo the token cannot see is not gone
#[rt::test]
async fn an_invisible_repo_does_not_mean_gone() {
    let world = set_up();
    let run = world.github.add_run(NewFakeRun { display_title: "orq-box-0123456789ab".into(), ..Default::default() });
    let ref_ = run_ref(run.borrow().id);
    // Access removed (GitHub then answers 404 for the repo and its runs alike).
    world.github.repos.borrow_mut().clear();
    assert_rejects(world.status(&ref_).await, "control repo Org/orquester-macos-boxes is not visible");
    assert_rejects(world.destroy(&ref_).await, "cannot be confirmed");
}

/// listManaged returns the active orq- runs
#[rt::test]
async fn list_managed_returns_the_active_runs() {
    let world = set_up();
    let add = |title: &str, status: &str, conclusion: Option<&str>| {
        let run = NewFakeRun {
            display_title: title.into(),
            status: Some(status.into()),
            conclusion: conclusion.map(Into::into),
            ..Default::default()
        };
        world.github.add_run(run).borrow().id.to_string()
    };
    let live = add("orq-box-live00000000", "in_progress", None);
    let queued = add("orq-box-queued000000", "queued", None);
    add("orq-box-done00000000", "completed", Some("success"));
    add("someone else's run", "in_progress", None);
    let managed = world.adapter.list_managed(&world.account, &world.options).await.unwrap();
    let shown: Vec<_> = managed.iter().map(|instance| (&instance.name, &instance.box_id, instance.state, &instance.ref_["runId"])).collect();
    assert_same(
        shown,
        json!([
            ["orq-box-queued000000", "box-queued000000", "pending", queued],
            ["orq-box-live00000000", "box-live00000000", "running", live]
        ]),
    );
}
