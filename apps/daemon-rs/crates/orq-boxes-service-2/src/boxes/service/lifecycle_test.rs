//! Port of apps/daemon/src/boxes/service/lifecycle.test.ts
use super::testing::{
    FakeAdapter, FakeAdapterOptions, FakeHub, FakeInstance, TestService, TestServiceOptions, connect_provider, isolated_box_connection, test_box_service, test_clock, until,
};
use super::reconciler::DESTROY_RETRY_MS;
use super::{BoxError, BoxService, BoxServiceDeps, CreateDeviceHostBoxRequest, CreateTemporaryBoxRequest, ManagedAgentHome};
use async_trait::async_trait;
use orq_api_5::api_pkg::{AccountSummary, BoxDestroyedReason, BoxErrorCode, BoxKind, BoxProviderId, BoxSummary, ProjectSummary, RepoVisibility};
use orq_boxes_1::boxes::contracts::{
    BoxAgentId, BoxConfigSync, BoxConnection, BoxEnsureSyncedOptions, BoxExecOptions, BoxProviderAdapter, BoxRegistry, BoxSyncProgress, BoxSyncScope, ProviderInstanceState,
};
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, LocalBoxConnection, LocalBoxConnectionOptions, local_box_connection};
use orq_boxes_service_1::boxes::service::lifecycle::{BoxAgentCliEnsured, BoxAgentClis, BoxClock};
use orq_boxes_service_1::boxes::service::projects::CreateBoxProjectInput;
use orq_boxes_service_1::boxes::service::settings::{BoxHostingAccounts, CreateBoxRepoOptions, ResolvedBoxClone};
use orq_config_3::config_pkg::{StoredBox, StoredBoxSetupStep, boxes_store_path};
use orq_root_4::boxes::service::errors::BoxServiceErrorCode;
use rt::abort::AbortSignal;
use rt::events::Subscription;
use rt::fs::MkdirOptions;
use rt::process::{SpawnSyncOptions, exec_file_sync};
use rt::stream::{FromOptions, Readable};
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, Error, Result, re};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn git(args: &[&str], cwd: &str) -> String {
    let mut env = rt::process::env();
    for (name, value) in [
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_AUTHOR_NAME", "t"),
        ("GIT_AUTHOR_EMAIL", "t@example.com"),
        ("GIT_COMMITTER_NAME", "t"),
        ("GIT_COMMITTER_EMAIL", "t@example.com"),
    ] {
        env.insert(name.into(), value.into());
    }
    exec_file_sync("git", args, SpawnSyncOptions { cwd: Some(cwd.into()), env: Some(env), ..Default::default() }).unwrap()
}

/// A bare repo with one commit on `main` and a `feature` branch.
fn bare_repo(root: &TempDir) -> String {
    root.write("seed/README.md", "hello\n");
    let (work, bare) = (root.join("seed"), root.join("app.git"));
    git(&["init", "-q", "-b", "main"], &work);
    git(&["add", "."], &work);
    git(&["commit", "-qm", "init"], &work);
    git(&["branch", "feature"], &work);
    git(&["clone", "-q", "--bare", &work, &bare], root.path());
    bare
}

/// A started service with one connected provider.
struct Setup {
    base: TempDir,
    adapter: Rc<FakeAdapter>,
    test: TestService,
}
impl Setup {
    async fn new(overrides: impl FnOnce(&mut BoxServiceDeps) + 'static) -> Self {
        Self::at(temp_dir("orq-box-life-"), FakeAdapter::new(FakeAdapterOptions::default()), overrides).await
    }
    async fn at(base: TempDir, adapter: Rc<FakeAdapter>, overrides: impl FnOnce(&mut BoxServiceDeps) + 'static) -> Self {
        let test = test_box_service(TestServiceOptions {
            adapters: vec![adapter.clone()],
            overrides: Some(Box::new(overrides)),
            ..TestServiceOptions::new(base.path())
        });
        test.service.start().await;
        connect_provider(&test.service, &adapter).await.unwrap();
        Self { base, adapter, test }
    }
    fn service(&self) -> &Rc<BoxService> {
        &self.test.service
    }
    fn hub(&self) -> &FakeHub {
        &self.test.hub
    }
    fn auto_connect(&self, connect: impl Fn(&str) -> Rc<LocalBoxConnection> + 'static) {
        self.hub().auto_connect.replace(Some(Rc::new(connect)));
    }
    async fn temporary(&self, thread_id: &str, lifetime_minutes: i64) -> Result<BoxSummary> {
        self.service().create_temporary_box(temporary(thread_id, lifetime_minutes, "x")).await
    }
    fn record(&self, id: &str) -> Rc<StoredBox> {
        self.service().registry.get(id).unwrap()
    }
    /// The one record there is.
    fn only(&self) -> Rc<StoredBox> {
        self.service().registry.list()[0].clone()
    }
    async fn on_disk(&self) -> Value {
        rt::json::parse(&read(&boxes_store_path(self.base.path())).await).unwrap()
    }
    /// `<base>/workspaces/acme`, made.
    async fn workspace(&self) -> String {
        let dir = self.base.join("workspaces/acme");
        mkdir(&dir).await;
        dir
    }
    async fn project(&self, git_account_id: Option<&str>, body: Value) -> ProjectSummary {
        let workspace_dir = self.workspace().await;
        let input = CreateBoxProjectInput { workspace: "acme".into(), workspace_dir, body, git_account_id: git_account_id.map(str::to_owned) };
        self.service().projects.create(input).await.unwrap()
    }
    async fn stop(&self) {
        self.service().stop().await;
    }
}

fn temporary(thread_id: &str, lifetime_minutes: i64, purpose_note: &str) -> CreateTemporaryBoxRequest {
    CreateTemporaryBoxRequest {
        thread_id: Some(thread_id.into()),
        kind: BoxKind::Linux,
        provider: None,
        size: None,
        region: None,
        image: None,
        lifetime_minutes,
        purpose_note: purpose_note.into(),
    }
}
fn device_host(provider: BoxProviderId, purpose_note: &str) -> CreateDeviceHostBoxRequest {
    CreateDeviceHostBoxRequest { kind: BoxKind::Linux, provider, size: "small".into(), image: None, lifetime_minutes: 60, purpose_note: purpose_note.into() }
}

fn local(box_id: &str) -> Rc<LocalBoxConnection> {
    local_box_connection(LocalBoxConnectionOptions { box_id: Some(box_id.into()), ..Default::default() })
}
fn local_with_kvm(box_id: &str, kvm: bool) -> Rc<LocalBoxConnection> {
    let sys = BoxSysInfoOverrides { kvm: Some(kvm), ..Default::default() };
    local_box_connection(LocalBoxConnectionOptions { box_id: Some(box_id.into()), sys, ..Default::default() })
}
fn isolated(home: &TempDir) -> impl Fn(&str) -> Rc<LocalBoxConnection> + 'static {
    let home = home.path().to_owned();
    move |box_id| isolated_box_connection(box_id, &home)
}

async fn mkdir(path: &str) {
    rt::fs::mkdir(path, MkdirOptions { recursive: true, ..Default::default() }).await.unwrap();
}
async fn read(path: &str) -> String {
    rt::fs::read_file_to_string(path).await.unwrap()
}

fn text(field: &Option<Option<String>>) -> String {
    field.clone().flatten().unwrap_or_default()
}
fn location() -> Value {
    json!({ "kind": "box", "boxKind": "linux", "provider": "hetzner", "size": "big", "region": "ash" })
}
fn box_id(project: &ProjectSummary) -> String {
    project.r#box.as_ref().unwrap().box_id.clone()
}
fn step(record: &StoredBox, id: &str) -> StoredBoxSetupStep {
    record.setup.iter().flatten().find(|step| step.id == id).unwrap().clone()
}
fn steps(record: &StoredBox) -> Vec<(String, String)> {
    record.setup.iter().flatten().map(|step| (step.id.clone(), step.state.clone())).collect()
}
fn owned(steps: &[(&str, &str)]) -> Vec<(String, String)> {
    steps.iter().map(|(id, state)| ((*id).into(), (*state).into())).collect()
}

/// `error instanceof BoxError` with that code.
#[track_caller]
fn refused<T>(result: Result<T>) -> (BoxServiceErrorCode, i64, String) {
    let error = result.err().expect("a refusal");
    let refusal = error.downcast_ref::<BoxError>().unwrap_or_else(|| panic!("not a BoxError: {error:?}"));
    (refusal.code, refusal.status, refusal.message.clone())
}

type EnsureSynced = Rc<dyn Fn(BoxSyncScope, BoxEnsureSyncedOptions) -> rt::LocalBoxFuture<'static, Result<()>>>;
/// A config sync whose only behaviour is `ensure_synced`.
struct FakeSync(EnsureSynced);
#[async_trait(?Send)]
impl BoxConfigSync for FakeSync {
    async fn ensure_synced(&self, _box_id: &str, scope: &BoxSyncScope, _signal: AbortSignal, options: BoxEnsureSyncedOptions) -> Result<()> {
        (self.0)(scope.clone(), options).await
    }
    fn watch(&self, _box_id: &str, _scope: &BoxSyncScope) -> Result<Subscription> {
        Ok(Subscription::new(|| {}))
    }
    async fn turn_ended(&self, _box_id: &str, _thread_id: &str) -> Result<()> {
        Ok(())
    }
}

/// a temporary box: the record is written before the provider call, then create → connect → ready
#[rt::test]
async fn a_temporary_box_is_recorded_then_created_and_connected() {
    let setup = Setup::new(|_| {}).await;
    setup.auto_connect(local);
    let seen = Rc::new(Cell::new(false));
    let (service, saw) = (setup.service().clone(), seen.clone());
    setup.adapter.on_create.replace(Some(Rc::new(move |request| {
        assert_eq!(service.registry.get(&request.box_id).map(|record| record.state.clone()).as_deref(), Some("provisioning"));
        saw.set(true);
    })));
    let made = setup.service().create_temporary_box(temporary("thread-1", 60, "build the engine")).await.unwrap();
    setup.adapter.on_create.replace(None);
    assert!(seen.get());
    let shown = rt::json::to_value(&made);
    assert_eq!(shown["state"], "ready");
    assert_eq!(shown["purpose"], "temporary");
    assert_eq!(shown["size"], "small", "the cheapest size");
    assert_eq!(shown["region"], "fsn1", "a region the size is offered in");
    assert_eq!(shown["hourlyUsd"], 0.05);
    assert!(shown["deadlineAt"].is_string(), "a temporary box has a deadline");
    let states: Vec<_> = shown["setup"].as_array().unwrap().iter().map(|step| json!([step["id"], step["state"]])).collect();
    assert_eq!(json!(states), json!([["create", "done"], ["connect", "done"], ["ready", "done"]]));
    let disk = setup.on_disk().await;
    let stored = &disk["boxes"][&made.id];
    assert_eq!(stored["state"], "ready");
    // The installation id (made with the first box) is in the name and the tags.
    let installation = stored["name"].as_str().unwrap().split('-').nth(1).unwrap().to_owned();
    assert!(re!("^[0-9a-f]{8}$").test(&installation), "{installation}");
    assert_eq!(disk["installationId"], installation.as_str());
    let request = setup.adapter.creates.borrow()[0].clone();
    assert_eq!(request.name, format!("orq-{installation}-{}", made.id));
    assert_eq!(rt::json::to_value(&request.tags), json!({ "orquester-box": made.id, "orquester-install": installation }));
    assert!(re!("^ssh-ed25519 [A-Za-z0-9+/=]+ orquester-box$").test(&request.ssh_public_key), "{}", request.ssh_public_key);
    let log = setup.service().setup_log(&made.id).await.unwrap();
    assert!(re!(r"\[connect\] Done").test(&log), "{log}");
    let token = setup.hub().tokens.borrow()[&made.id].clone();
    assert!(!log.contains(&token), "the bootstrap token never reaches the setup log");
    setup.stop().await;
}

/// the connect step keeps orq-agent's KVM report on the record and the summary (unknown from older agents)
#[rt::test]
async fn the_connect_step_keeps_the_kvm_report() {
    let setup = Setup::new(|_| {}).await;
    setup.auto_connect(|id| local_with_kvm(id, true));
    let with_kvm = setup.temporary("thread-1", 60).await.unwrap();
    assert_eq!(with_kvm.kvm, Some(true));
    assert_eq!(setup.on_disk().await["boxes"][&with_kvm.id]["kvm"], true);
    assert!(setup.adapter.creates.borrow()[0].prepare.is_none(), "only device hosts prepare devices");

    setup.auto_connect(|id| local_with_kvm(id, false));
    assert_eq!(setup.temporary("thread-2", 60).await.unwrap().kvm, Some(false));

    setup.auto_connect(local);
    let older = setup.temporary("thread-3", 60).await.unwrap();
    assert!(rt::json::to_value(&older).get("kvm").is_none(), "an orq-agent without the probe leaves it unknown");
    setup.stop().await;
}

/// a failed create tears the box down (provisioning-failed) and the caller sees why
#[rt::test]
async fn a_failed_create_tears_the_box_down() {
    let setup = Setup::new(|_| {}).await;
    setup.adapter.fail_create.replace(Some(Error::new("quota exceeded")));
    let (_, _, message) = refused(setup.temporary("t", 30).await);
    assert!(message.contains("quota exceeded"), "{message}");
    let record = setup.only();
    assert_eq!(record.state, "destroyed");
    assert_eq!(text(&record.destroyed_reason), "provisioning-failed");
    setup.stop().await;
}

/// a box that never connects is destroyed at the provider
#[rt::test]
async fn a_box_that_never_connects_is_destroyed() {
    let setup = Setup::new(|_| {}).await;
    setup.hub().refuse_connect.replace(Some(Error::new("timed out")));
    assert!(setup.temporary("t", 30).await.is_err());
    let record = setup.only();
    assert_eq!(record.state, "destroyed");
    assert!(text(&record.state_reason).contains("did not connect"), "{:?}", record.state_reason);
    assert_eq!(*setup.adapter.destroyed.borrow(), ["i-1"]);
    assert!(setup.adapter.instances.borrow().is_empty());
    assert_eq!(*setup.hub().revoked.borrow(), [record.id.clone()]);
    setup.stop().await;
}

/// a project box: host paths, config sync, clone at a ref with the workspace identity, toolchain, ready
#[rt::test]
async fn a_project_box_runs_every_step() {
    let (root, box_home) = (temp_dir("orq-box-repo-"), temp_dir("orq-box-home-"));
    let bare = bare_repo(&root);
    let base = temp_dir("orq-box-life-");
    let home = base.join("daemon/agent-accounts/claude/acc-1/home");
    let synced: Rc<RefCell<Vec<BoxSyncScope>>> = Rc::default();
    let scopes = synced.clone();
    let setup = Setup::at(base, FakeAdapter::new(FakeAdapterOptions::default()), move |deps| {
        deps.managed_agent_homes = Rc::new(move || vec![ManagedAgentHome { agent: BoxAgentId::Claude, account_id: "acc-1".into(), home: home.clone() }]);
        deps.config_sync = Some(Rc::new(FakeSync(Rc::new(move |scope, _| {
            scopes.borrow_mut().push(scope);
            Box::pin(async { Ok(()) })
        }))));
    })
    .await;
    setup.auto_connect(isolated(&box_home));

    let project = setup.project(Some("acct"), json!({ "source": "clone", "url": bare, "name": "app", "ref": "feature", "location": location() })).await;
    assert_eq!(rt::json::to_value(&project)["box"]["state"], "provisioning");
    setup.service().settled().await;

    let record = setup.record(&box_id(&project));
    assert_eq!(record.state, "ready", "{:?}", record.state_reason);
    assert_eq!(
        steps(&record),
        owned(&[
            ("create", "done"),
            ("connect", "done"),
            ("paths", "done"),
            ("config", "done"),
            ("tooling", "skipped"),
            ("clone", "done"),
            ("toolchain", "done"),
            ("agents", "skipped"),
            ("ready", "done"),
        ])
    );
    assert_eq!(record.project.clone().flatten().unwrap().r#ref.as_deref(), Some("feature"));
    assert_eq!(synced.borrow().len(), 1);
    let app = setup.base.join("workspaces/acme/app");
    assert_eq!(read(&rt::path::join(&[&app, "README.md"])).await, "hello\n");
    assert_eq!(git(&["rev-parse", "--abbrev-ref", "HEAD"], &app).trim(), "feature");
    let gitconfig = read(&box_home.join(".gitconfig")).await;
    assert!(gitconfig.contains("name = Octo Cat"), "{gitconfig}");
    assert!(gitconfig.contains("email = octo@example.com"), "{gitconfig}");
    // SSH only: no credential helper, the account's HTTPS URLs rewritten, the git host's keys pinned.
    assert!(!gitconfig.contains("git-credential"), "{gitconfig}");
    assert!(gitconfig.contains("helper = \n"), "{gitconfig}");
    assert!(gitconfig.contains("[url \"git@github.com:\"]\n\tinsteadOf = https://github.com/"), "{gitconfig}");
    assert!(re!("sshCommand = ssh -o UserKnownHostsFile=.* -o StrictHostKeyChecking=yes").test(&gitconfig), "{gitconfig}");
    assert!(!gitconfig.contains("ghp_"), "no token in the box");
    let known_hosts = read(&box_home.join(".ssh/orquester_known_hosts")).await;
    assert!(re!(r"^github\.com ssh-ed25519 ", "m").test(&known_hosts), "{known_hosts}");
    // The host paths a box mirrors were created.
    for path in ["daemon/agent-accounts", "daemon/agent/threads"] {
        assert!(rt::fs::stat(&setup.base.join(path)).await.unwrap().is_directory(), "{path}");
    }
    setup.stop().await;
}

#[derive(Default)]
struct FakeClis {
    ensured: RefCell<Vec<BoxAgentId>>,
    codex_fails: Cell<bool>,
}
#[async_trait(?Send)]
impl BoxAgentClis for FakeClis {
    async fn ensure(&self, _connection: Rc<dyn BoxConnection>, agent: BoxAgentId, on_progress: Rc<dyn for<'l> Fn(&'l str)>) -> Result<BoxAgentCliEnsured> {
        self.ensured.borrow_mut().push(agent);
        if agent == BoxAgentId::Codex && self.codex_fails.get() {
            return Err(Error::new("Codex is not installed in the box, and `npm install -g @openai/codex` failed there."));
        }
        on_progress(&format!("checked {}", agent.as_str()));
        Ok(BoxAgentCliEnsured { installed: agent == BoxAgentId::Codex })
    }
}

/// the agents step puts each managed account's agent CLI in the box once; a failed install fails the step, not the box
#[rt::test]
async fn the_agents_step_installs_each_cli_once() {
    let (base, box_home) = (temp_dir("orq-box-life-"), temp_dir("orq-box-home-"));
    let clis = Rc::new(FakeClis::default());
    let agent_clis = clis.clone();
    let home = |agent: BoxAgentId, id: &str| ManagedAgentHome {
        agent,
        account_id: id.into(),
        home: base.join(&format!("daemon/agent-accounts/{}/{id}/home", agent.as_str())),
    };
    let homes = vec![home(BoxAgentId::Claude, "c-1"), home(BoxAgentId::Claude, "c-2"), home(BoxAgentId::Codex, "x-1")];
    let setup = Setup::at(base, FakeAdapter::new(FakeAdapterOptions::default()), move |deps| {
        deps.managed_agent_homes = Rc::new(move || homes.clone());
        deps.agent_clis = Some(agent_clis);
    })
    .await;
    setup.auto_connect(isolated(&box_home));

    let ok = box_id(&setup.project(None, json!({ "source": "empty", "name": "one", "location": location() })).await);
    setup.service().settled().await;
    assert_eq!(clis.ensured.take(), [BoxAgentId::Claude, BoxAgentId::Codex], "one install per agent, not per account");
    let agents = step(&setup.record(&ok), "agents");
    assert_eq!(agents.state, "done");
    assert_eq!(text(&agents.message), "Installed Codex; Claude already there.");
    let log = setup.service().setup_log(&ok).await.unwrap();
    assert!(log.contains("[agents] checked claude"), "{log}");

    clis.codex_fails.set(true);
    let failed = box_id(&setup.project(None, json!({ "source": "empty", "name": "two", "location": location() })).await);
    setup.service().settled().await;
    let record = setup.record(&failed);
    assert_eq!(clis.ensured.take(), [BoxAgentId::Claude, BoxAgentId::Codex]);
    let agents = step(&record, "agents");
    assert_eq!(agents.state, "failed");
    assert_eq!(text(&agents.message), "Could not install Codex; see the setup log.");
    assert_eq!(record.state, "ready");
    assert!(text(&record.state_reason).contains("Install the agent CLIs"), "{:?}", record.state_reason);
    let log = setup.service().setup_log(&failed).await.unwrap();
    assert!(log.contains("[agents] Codex: Codex is not installed in the box"), "{log}");
    setup.stop().await;
}

/// a Node.js install that fails fails the toolchain step and no other, on a rented box that tried libatomic too; the box is still ready
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn a_failed_node_install_fails_only_the_toolchain_step() {
    let box_home = temp_dir("orq-box-home-");
    let setup = Setup::new(|_| {}).await;
    let node_scripts: Rc<RefCell<Vec<String>>> = Rc::default();
    let (connect, scripts) = (isolated(&box_home), node_scripts.clone());
    setup.auto_connect(move |id| {
        let connection = connect(id);
        let exec = connection.exec.borrow().clone();
        let scripts = scripts.clone();
        connection.exec.replace(Rc::new(move |options: BoxExecOptions| {
            if !options.command.contains("command -v npm") {
                return exec(options);
            }
            scripts.borrow_mut().push(options.command.clone());
            exec(BoxExecOptions { command: "exit 127".into(), ..options })
        }));
        connection
    });
    let project = setup.project(None, json!({ "source": "empty", "name": "one", "location": location() })).await;
    setup.service().settled().await;
    let record = setup.record(&box_id(&project));
    let toolchain = step(&record, "toolchain");
    assert_eq!(toolchain.state, "failed");
    assert!(text(&toolchain.message).contains("Node.js"), "{:?}", toolchain.message);
    assert_eq!(record.state, "ready");
    assert_eq!(node_scripts.borrow().len(), 1);
    assert!(node_scripts.borrow()[0].contains("libatomic"));
    setup.stop().await;
}

/// the toolchain step reads a version file that arrives in chunks splitting a character
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn the_toolchain_step_reads_a_version_file_whose_chunks_split_a_character() {
    let box_home = temp_dir("orq-box-home-");
    let setup = Setup::new(|_| {}).await;
    let version_file = setup.base.join("workspaces/acme/one/.python-version");
    let connect = isolated(&box_home);
    setup.auto_connect(move |id| {
        let connection = connect(id);
        let exec = connection.exec.borrow().clone();
        connection.exec.replace(Rc::new(move |options: BoxExecOptions| {
            if options.command.contains("mise") { exec(BoxExecOptions { command: "true".into(), ..options }) } else { exec(options) }
        }));
        let request = connection.request.borrow().clone();
        let version_file = version_file.clone();
        connection.request.replace(Rc::new(move |method, params, options| {
            if method != "fs.stat" || params["path"] != version_file.as_str() {
                return request(method, params, options);
            }
            let stat = json!({ "path": version_file, "kind": "file", "size": 7, "mtimeMs": 0, "mode": 0o644 });
            Box::pin(async move { Ok(stat) })
        }));
        // The no-break space after the version, which the planner trims, is C2 A0.
        connection.read_file.replace(Rc::new(|_, _| {
            let chunks = [b"3.12\xc2".to_vec(), b"\xa0\n".to_vec()];
            Box::pin(async move { Ok(Readable::from_chunks_with(chunks, FromOptions { bytes: true, ..Default::default() })) })
        }));
        connection
    });
    let project = setup.project(None, json!({ "source": "empty", "name": "one", "location": location() })).await;
    setup.service().settled().await;
    let toolchain = step(&setup.record(&box_id(&project)), "toolchain");
    assert_eq!(text(&toolchain.message), "install mise; mise use -g python@3.12");
    setup.stop().await;
}

/// the config step says which account it syncs and how many files are sent, at most once a second
#[rt::test]
async fn the_config_step_reports_its_progress_once_a_second() {
    const COMPARING: &str = "Claude account 1 of 2 · comparing files";
    const SENDING: &str = "Claude account 1 of 2 · 1,240 of 2,000 files";
    let (base, root, box_home) = (temp_dir("orq-box-life-"), temp_dir("orq-box-repo-"), temp_dir("orq-box-home-"));
    let bare = bare_repo(&root);
    let now = Rc::new(Cell::new(rt::date::parse_ms("2026-10-23T10:00:00Z").unwrap()));
    let messages: Rc<RefCell<Vec<String>>> = Rc::default();
    let shown = rt::events::Emitter::<()>::default();
    let saw_message = {
        let (messages, shown) = (messages.clone(), shown.clone());
        move |want: &'static str| {
            let seen = Deferred::new();
            let (messages, resolved) = (messages.clone(), seen.clone());
            let check = move || {
                if messages.borrow().iter().any(|message| message == want) {
                    resolved.resolve(());
                }
            };
            check();
            let listener = shown.on(move |()| check());
            async move {
                seen.promise().await;
                listener.off();
            }
        }
    };
    let (h1, h2) = (base.join("h1"), base.join("h2"));
    let managed = |id: &str, home: &str| ManagedAgentHome { agent: BoxAgentId::Claude, account_id: id.into(), home: home.into() };
    let homes = vec![managed("acc-1", &h1), managed("acc-2", &h2)];
    let clock = now.clone();
    let setup = Setup::at(base, FakeAdapter::new(FakeAdapterOptions::default()), move |deps| {
        let (read_clock, moved) = (clock.clone(), clock);
        deps.clock = Some(test_clock(Some(Rc::new(move || read_clock.get()))));
        deps.managed_agent_homes = Rc::new(move || homes.clone());
        deps.config_sync = Some(Rc::new(FakeSync(Rc::new(move |scope, options| {
            let (h1, h2, now, saw_message) = (h1.clone(), h2.clone(), moved.clone(), saw_message.clone());
            Box::pin(async move {
                assert_eq!(scope.config_roots, [h1.clone(), h2], "one call for the agent's homes");
                let progress = options.on_progress.expect("a progress listener");
                saw_message(COMPARING).await;
                now.set(now.get() + 1500);
                progress(BoxSyncProgress { root: h1.clone(), done: 1240, total: 2000 });
                saw_message(SENDING).await;
                // Within the second: not written (the newest line replaces it, or the step ends first).
                progress(BoxSyncProgress { root: h1, done: 1500, total: 2000 });
                Ok(())
            })
        }))));
    })
    .await;
    let (registry, written, seen) = (setup.service().registry.clone(), messages.clone(), Rc::new(RefCell::new(String::new())));
    let last_box = seen.clone();
    let changes = setup.service().registry.on_change(Rc::new(move |id| {
        let Some(record) = registry.get(id) else { return };
        let Some(message) = record.setup.iter().flatten().find(|step| step.id == "config").and_then(|step| step.message.clone().flatten()) else { return };
        if message.is_empty() || written.borrow().last() == Some(&message) {
            return;
        }
        seen.replace(id.to_owned());
        written.borrow_mut().push(message);
        shown.emit(&());
    }));
    setup.auto_connect(isolated(&box_home));
    setup.project(Some("acct"), json!({ "source": "clone", "url": bare, "name": "app", "location": location() })).await;
    setup.service().settled().await;
    assert_eq!(*messages.borrow(), [COMPARING, SENDING, "2 account homes synced."]);
    assert_eq!(step(&setup.record(&last_box.borrow()), "config").state, "done");
    changes.off();
    setup.stop().await;
}

/// a destroy the provider does not confirm leaves destroy-failed; a retry succeeds
#[rt::test]
async fn an_unconfirmed_destroy_is_destroy_failed_until_a_retry() {
    let setup = Setup::new(|_| {}).await;
    setup.auto_connect(local);
    let made = setup.temporary("t", 30).await.unwrap();

    setup.adapter.fail_destroy.replace(Some(Error::new("503 from the API")));
    let (code, ..) = refused(setup.service().destroy_box(&made.id, BoxDestroyedReason::Agent, None).await);
    assert_eq!(code, BoxErrorCode::BoxProviderError);
    assert_eq!(setup.record(&made.id).state, "destroy-failed");
    assert_eq!(setup.adapter.instances.borrow().len(), 1, "still there");

    setup.adapter.fail_destroy.replace(None);
    let destroyed = setup.service().destroy_box(&made.id, BoxDestroyedReason::Agent, None).await.unwrap();
    assert_eq!(rt::json::to_value(&destroyed.state), "destroyed");
    assert_eq!(destroyed.destroyed_reason, Some(BoxDestroyedReason::Agent));
    assert!(setup.adapter.instances.borrow().is_empty());
    setup.stop().await;
}

/// An instance `id` of a box in the fake cloud, made before the daemon started.
fn left_over(adapter: &FakeAdapter, id: &str, box_id: &str) {
    let instance = FakeInstance {
        id: id.into(),
        name: format!("orq-{box_id}"),
        box_id: Some(box_id.into()),
        state: ProviderInstanceState::Running,
        created_at: rt::date::now_iso(),
    };
    adapter.instances.borrow_mut().insert(id.into(), instance);
}
async fn store_boxes(base: &TempDir, store: Value) {
    let file = boxes_store_path(base.path());
    mkdir(&rt::path::dirname(&file)).await;
    rt::fs::write_file(&file, rt::json::stringify(&store)).await.unwrap();
}

/// a temporary box left provisioning by a restart is torn down and its found instance destroyed
#[rt::test]
async fn a_temporary_box_left_provisioning_is_torn_down() {
    let (base, adapter) = (temp_dir("orq-box-life-"), FakeAdapter::new(FakeAdapterOptions::default()));
    left_over(&adapter, "i-9", "abcdefabcdef");
    store_boxes(
        &base,
        json!({
            "version": 1,
            "boxes": {
                "abcdefabcdef": {
                    "id": "abcdefabcdef",
                    "purpose": "temporary",
                    "kind": "linux",
                    "provider": "hetzner",
                    "region": "fsn1",
                    "size": "small",
                    "name": "orq-abcdefabcdef",
                    "createdAt": rt::date::now_iso(),
                    "state": "provisioning",
                    "setup": [{ "id": "create", "label": "Create", "state": "running" }]
                }
            }
        }),
    )
    .await;
    let setup = Setup::at(base, adapter, |_| {}).await;
    setup.auto_connect(local);
    // A temporary box mid-setup is torn down (nobody waits for it); its found instance is destroyed.
    setup.service().reconcile_now().await.unwrap();
    setup.service().settled().await;
    let record = setup.record("abcdefabcdef");
    assert_eq!(record.state, "destroyed");
    assert_eq!(text(&record.destroyed_reason), "provisioning-failed");
    assert_eq!(*setup.adapter.destroyed.borrow(), ["i-9"]);
    setup.stop().await;
}

/// a project box left provisioning by a restart finishes its setup
#[rt::test]
async fn a_project_box_left_provisioning_finishes_its_setup() {
    let (base, adapter) = (temp_dir("orq-box-life-"), FakeAdapter::new(FakeAdapterOptions::default()));
    let path = base.join("workspaces/acme/empty");
    mkdir(&path).await;
    left_over(&adapter, "i-7", "0123456789ab");
    store_boxes(
        &base,
        json!({
            "boxes": {
                "0123456789ab": {
                    "id": "0123456789ab",
                    "purpose": "project",
                    "kind": "linux",
                    "provider": "hetzner",
                    "region": "fsn1",
                    "size": "small",
                    "name": "orq-0123456789ab",
                    "createdAt": rt::date::now_iso(),
                    "state": "provisioning",
                    "providerRef": { "id": "i-7" },
                    "project": { "workspace": "acme", "name": "empty", "path": path, "source": "empty" },
                    "setup": [
                        { "id": "create", "label": "Create", "state": "done" },
                        { "id": "connect", "label": "Connect", "state": "running" }
                    ]
                }
            }
        }),
    )
    .await;
    let box_home = temp_dir("orq-box-home-");
    let setup = Setup::at(base, adapter, |_| {}).await;
    setup.auto_connect(isolated(&box_home));
    setup.service().reconcile_now().await.unwrap();
    setup.service().settled().await;
    let record = setup.record("0123456789ab");
    assert_eq!(record.state, "ready", "{:?}", record.state_reason);
    assert!(setup.adapter.creates.borrow().is_empty(), "nothing was created twice");
    assert!(text(&step(&record, "clone").message).contains("empty project"));
    setup.stop().await;
}

/// A Linux project box of boxes.json at the fake cloud, with `fields`.
fn project_box(id: &str, fields: Value) -> Value {
    let mut record = json!({
        "id": id,
        "purpose": "project",
        "kind": "linux",
        "provider": "hetzner",
        "region": "fsn1",
        "size": "small",
        "name": format!("orq-{id}"),
        "createdAt": rt::date::now_iso(),
    });
    record.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    record
}

/// a box whose orq-agent does not come back after a restart says that, not what its finished connect step said
#[rt::test]
async fn a_box_that_does_not_come_back_after_a_restart_says_so() {
    let (base, adapter) = (temp_dir("orq-box-life-"), FakeAdapter::new(FakeAdapterOptions::default()));
    left_over(&adapter, "i-7", "0123456789ab");
    let fields = json!({
        "state": "provisioning",
        "providerRef": { "id": "i-7" },
        "project": { "workspace": "acme", "name": "app", "path": base.join("workspaces/acme/app"), "source": "empty" },
        "setup": [
            { "id": "create", "label": "Create", "state": "done" },
            { "id": "connect", "label": "Connect", "state": "done", "message": "Ubuntu 24.04, x64, orq-agent 1.2" },
            { "id": "paths", "label": "Paths", "state": "running" }
        ]
    });
    store_boxes(&base, json!({ "boxes": { "0123456789ab": project_box("0123456789ab", fields) } })).await;
    let test = test_box_service(TestServiceOptions { adapters: vec![adapter.clone()], ..TestServiceOptions::new(base.path()) });
    test.hub.refuse_connect.replace(Some(Error::new("timed out")));
    test.service.start().await;
    connect_provider(&test.service, &adapter).await.unwrap();
    test.service.reconcile_now().await.unwrap();
    test.service.settled().await;
    let record = test.service.registry.get("0123456789ab").unwrap();
    assert_eq!(text(&record.destroyed_reason), "provisioning-failed");
    let reason = text(&record.state_reason);
    assert!(re!(r"failed: orq-agent did not connect within \d+ min \(timed out\)\.$").test(&reason), "{reason}");
    assert_eq!(step(&record, "connect").state, "failed");
    assert!(test.service.setup_log(&record.id).await.unwrap().contains("[connect] Failed: orq-agent did not connect"));
    test.service.stop().await;
}

/// a destroy tried again keeps the message of the one that failed, unless it has another reason
#[rt::test]
async fn a_retried_destroy_keeps_its_message() {
    let now = Rc::new(Cell::new(rt::time::now_ms()));
    let clock = now.clone();
    let setup = Setup::new(move |deps| deps.clock = Some(test_clock(Some(Rc::new(move || clock.get()))))).await;
    setup.hub().refuse_connect.replace(Some(Error::new("timed out")));
    setup.adapter.fail_destroy.replace(Some(Error::new("503 from the API")));
    let mut failed = vec![];
    for thread_id in ["t1", "t2"] {
        assert!(setup.temporary(thread_id, 600).await.is_err());
        let records = setup.service().registry.list();
        let record = records.iter().find(|record| text(&record.thread_id) == thread_id).unwrap();
        assert_eq!(record.state, "destroy-failed");
        failed.push(record.id.clone());
    }
    let (retried, asked) = (&failed[0], &failed[1]);
    assert!(setup.service().destroy_box(asked, BoxDestroyedReason::Agent, None).await.is_err());

    setup.service().reconcile_now().await.unwrap();
    setup.adapter.fail_destroy.replace(None);
    now.set(now.get() + DESTROY_RETRY_MS[0]);
    setup.service().reconcile_now().await.unwrap();
    setup.service().settled().await;
    assert_eq!(text(&setup.record(retried).destroyed_reason), "provisioning-failed");
    let reason = text(&setup.record(retried).state_reason);
    assert!(reason.contains("did not connect"), "{reason}");
    assert_eq!(text(&setup.record(asked).state_reason), "Destroyed by the agent.");
    setup.stop().await;
}

/// deleting a box project destroys and lets go of every box that names its path
#[rt::test]
async fn deleting_a_project_lets_go_of_every_box_of_its_path() {
    let (base, adapter) = (temp_dir("orq-box-life-"), FakeAdapter::new(FakeAdapterOptions::default()));
    let path = base.join("workspaces/acme/app");
    let project = json!({ "workspace": "acme", "name": "app", "path": path, "source": "empty" });
    let [first, second, third] = ["aaaaaaaaaaaa", "bbbbbbbbbbbb", "cccccccccccc"];
    left_over(&adapter, second, second);
    left_over(&adapter, third, third);
    let live = |id: &str, created_at: &str| {
        project_box(id, json!({ "state": "ready", "createdAt": created_at, "providerRef": { "id": id }, "project": project }))
    };
    let boxes = json!({
        first: project_box(first, json!({ "state": "destroyed", "createdAt": "2026-10-01T00:00:00.000Z", "project": project })),
        second: live(second, "2026-10-02T00:00:00.000Z"),
        third: live(third, "2026-10-03T00:00:00.000Z"),
    });
    store_boxes(&base, json!({ "boxes": boxes })).await;
    let setup = Setup::at(base, adapter, |_| {}).await;
    setup.service().projects.before_delete(&path).await.unwrap();
    let mut destroyed = setup.adapter.destroyed.borrow().clone();
    destroyed.sort();
    assert_eq!(destroyed, [second, third]);
    setup.service().projects.after_delete(&path).await.unwrap();
    assert!(setup.service().registry.project_record(&path).is_none());
    setup.stop().await;
}

/// two creates of one box project at once make one box; the other is refused
#[rt::test]
async fn two_creates_at_once_make_one_box() {
    let setup = Setup::new(|_| {}).await;
    setup.hub().refuse_connect.replace(Some(Error::new("timed out")));
    let create = || {
        let (service, workspace_dir) = (setup.service().clone(), setup.base.join("workspaces/acme"));
        async move {
            let body = json!({ "name": "app", "location": location() });
            service.projects.create(CreateBoxProjectInput { workspace: "acme".into(), workspace_dir, body, git_account_id: None }).await
        }
    };
    let results = rt::promise::all_settled([create(), create()]).await;
    let refusals: Vec<_> = results.into_iter().filter(Result::is_err).map(refused).collect();
    assert_eq!(refusals, [(BoxErrorCode::BoxInvalidRequest.into(), 409, "\"app\" is already being created.".to_owned())]);
    assert_eq!(setup.service().registry.list().len(), 1);
    setup.service().settled().await;
    create().await.unwrap();
    assert_eq!(setup.service().registry.list().len(), 2, "a finished create no longer holds the name");
    setup.service().settled().await;
    setup.stop().await;
}

/// Hosting accounts that refuse every new repository, keeping the visibility asked for.
#[derive(Default)]
struct NoMoreRepos {
    asked: RefCell<Vec<RepoVisibility>>,
}
#[async_trait(?Send)]
impl BoxHostingAccounts for NoMoreRepos {
    async fn list(&self) -> Result<Vec<AccountSummary>> {
        Ok(vec![])
    }
    async fn token(&self, _account_id: &str) -> Result<Option<String>> {
        Ok(None)
    }
    async fn resolve_clone(&self, _account_id: &str, input: &str) -> Result<ResolvedBoxClone> {
        Ok(ResolvedBoxClone { url: input.into(), name: "app".into() })
    }
    async fn create_repo(&self, _account_id: &str, options: CreateBoxRepoOptions) -> Result<String> {
        self.asked.borrow_mut().push(options.visibility);
        Err(Error::new("no more repositories"))
    }
}

/// a new repo of a box project is public only when asked
#[rt::test]
async fn a_new_repo_is_public_only_when_asked() {
    let accounts = Rc::new(NoMoreRepos::default());
    let given = accounts.clone();
    let setup = Setup::new(move |deps| deps.accounts = given).await;
    for visibility in [json!("public"), json!("private"), json!("internal"), Value::Null] {
        let body = json!({ "source": "create", "owner": "octo", "name": "app", "visibility": visibility, "location": location() });
        let workspace_dir = setup.base.join("workspaces/acme");
        let input = CreateBoxProjectInput { workspace: "acme".into(), workspace_dir, body, git_account_id: Some("acct".into()) };
        assert!(setup.service().projects.create(input).await.err().unwrap().message().contains("no more repositories"));
    }
    use RepoVisibility::{Private, Public};
    assert_eq!(*accounts.asked.borrow(), [Public, Private, Private, Private]);
    setup.stop().await;
}

/// disconnect → unreachable after the window → ready on reconnect
#[rt::test]
async fn a_disconnected_box_is_unreachable_until_it_reconnects() {
    let now = Rc::new(Cell::new(rt::time::now_ms()));
    let clock = now.clone();
    let setup = Setup::new(move |deps| deps.clock = Some(test_clock(Some(Rc::new(move || clock.get()))))).await;
    let connection = local("x");
    let shared = connection.clone();
    setup.auto_connect(move |_| shared.clone());
    let made = setup.temporary("t", 600).await.unwrap();
    setup.hub().disconnect(&made.id);
    now.set(now.get() + 61_000);
    setup.service().reconcile_now().await.unwrap();
    assert_eq!(setup.record(&made.id).state, "unreachable");
    connection.set_connected(true);
    setup.hub().connect(&made.id, connection);
    setup.service().settled().await;
    // The connection change is recorded asynchronously; wait for its store write.
    let (registry, id) = (setup.service().registry.clone(), made.id.clone());
    until(setup.service(), move || registry.get(&id).unwrap().state == "ready").await;
    assert_eq!(setup.record(&made.id).state_reason, Some(None));
    setup.stop().await;
}

/// with the plugin off, new boxes are refused and existing ones keep running
#[rt::test]
async fn with_the_plugin_off_new_boxes_are_refused() {
    let setup = Setup::new(|_| {}).await;
    setup.auto_connect(local);
    let made = setup.temporary("t", 30).await.unwrap();
    setup.test.set_enabled(false);
    assert!(!setup.service().enabled());
    let (code, ..) = refused(setup.temporary("t", 30).await);
    assert_eq!(code, BoxErrorCode::BoxesDisabled);
    assert_eq!(setup.record(&made.id).state, "ready");
    assert_eq!(setup.adapter.instances.borrow().len(), 1);
    setup.stop().await;
}

/// without orq-agent builds (no Go on the host) nothing is created and the refusal says why
#[rt::test]
async fn without_agent_builds_nothing_is_created() {
    let version: Rc<RefCell<Option<String>>> = Rc::default();
    let builds = version.clone();
    let setup = Setup::new(move |deps| {
        deps.agent_builds = Some(Rc::new(move || {
            let current = builds.borrow().clone();
            Box::pin(async move { Ok(current) })
        }));
    })
    .await;
    let (code, _, message) = refused(setup.service().start_temporary_box(temporary("t", 30, "x")).await);
    assert_eq!(code, BoxServiceErrorCode::BoxesUnavailable);
    assert!(message.contains("orq-agent builds are unavailable"), "{message}");
    assert!(setup.service().registry.list().is_empty());
    assert!(setup.adapter.instances.borrow().is_empty());
    version.replace(Some("1".into()));
    setup.auto_connect(local);
    assert_eq!(rt::json::to_value(&setup.temporary("t", 30).await.unwrap().state), "ready");
    setup.stop().await;
}

/// a destroy during the provider's create call waits for it and destroys what it made
#[rt::test]
async fn a_destroy_during_create_destroys_what_it_made() {
    let setup = Setup::new(|_| {}).await;
    let (hold, calling) = (Deferred::new(), Deferred::new());
    setup.adapter.hold_create.replace(Some(hold.promise()));
    let called = calling.clone();
    setup.adapter.on_create.replace(Some(Rc::new(move |_| _ = called.resolve(()))));
    let made = setup.service().start_temporary_box(temporary("t", 30, "x")).await.unwrap();
    calling.promise().await;
    let (service, id) = (setup.service().clone(), made.id.clone());
    let destroying = rt::spawn(async move { service.destroy_box(&id, BoxDestroyedReason::Agent, None).await });
    hold.resolve(());
    let destroyed = destroying.await.unwrap();
    assert_eq!(rt::json::to_value(&destroyed.state), "destroyed");
    assert_eq!(destroyed.destroyed_reason, Some(BoxDestroyedReason::Agent));
    assert_eq!(*setup.adapter.destroyed.borrow(), ["i-1"], "the instance the create made is destroyed");
    assert!(setup.adapter.instances.borrow().is_empty());
    setup.stop().await;
}

/// a create that failed after the provider accepted it: destroy finds the instance by its marker
#[rt::test]
async fn a_create_lost_after_accept_is_found_by_its_marker() {
    let setup = Setup::new(|_| {}).await;
    setup.adapter.fail_create_after_accept.replace(Some(Error::new("socket hang up")));
    let error = setup.temporary("t", 30).await.err().unwrap();
    assert!(error.message().contains("socket hang up"), "{error:?}");
    let record = setup.only();
    assert_eq!(record.state, "destroyed");
    assert_eq!(rt::json::to_value(&record.provider_ref), json!({ "id": "i-1" }), "the found instance is recorded");
    assert_eq!(*setup.adapter.destroyed.borrow(), ["i-1"]);
    assert!(setup.adapter.instances.borrow().is_empty());
    setup.stop().await;
}

/// without a ref, a lookup that cannot list leaves destroy-failed (never destroyed unconfirmed)
#[rt::test]
async fn a_lookup_that_cannot_list_leaves_destroy_failed() {
    let setup = Setup::new(|_| {}).await;
    setup.adapter.fail_create_after_accept.replace(Some(Error::new("socket hang up")));
    setup.adapter.fail_list.replace(Some(Error::new("503 Service Unavailable")));
    assert!(setup.temporary("t", 30).await.is_err());
    let record = setup.only();
    assert_eq!(record.state, "destroy-failed");
    let reason = text(&record.state_reason);
    assert!(reason.contains("Could not check whether Fake Cloud created the machine"), "{reason}");
    assert_eq!(setup.adapter.instances.borrow().len(), 1, "still there, and still on the record's books");

    setup.adapter.fail_list.replace(None);
    let destroyed = setup.service().destroy_box(&record.id, BoxDestroyedReason::Agent, None).await.unwrap();
    assert_eq!(rt::json::to_value(&destroyed.state), "destroyed");
    assert!(setup.adapter.instances.borrow().is_empty());
    setup.stop().await;
}

/// a failed status poll during a destroy is retried, not taken as a failed destroy
#[rt::test]
async fn a_failed_status_poll_is_retried() {
    let setup = Setup::new(|_| {}).await;
    setup.auto_connect(local);
    let made = setup.temporary("t", 30).await.unwrap();
    setup.adapter.fail_status_times.set(2);
    let destroyed = setup.service().destroy_box(&made.id, BoxDestroyedReason::Agent, None).await.unwrap();
    assert_eq!(rt::json::to_value(&destroyed.state), "destroyed");
    assert_eq!(setup.adapter.fail_status_times.get(), 0);
    setup.stop().await;
}

/// an instance deleted at the provider: the box is destroyed, and the adapter's destroy cleans up what was made with it
#[rt::test]
async fn an_instance_deleted_at_the_provider_is_cleaned_up_after() {
    let setup = Setup::new(|_| {}).await;
    setup.auto_connect(local);
    let made = setup.temporary("t", 30).await.unwrap();
    let id = setup.adapter.instances.borrow().keys().next().unwrap().clone();
    setup.adapter.instances.borrow_mut().clear();
    setup.service().reconcile_now().await.unwrap();
    setup.service().settled().await;
    assert_eq!(text(&setup.record(&made.id).destroyed_reason), "provider-gone");
    assert_eq!(*setup.adapter.destroyed.borrow(), [id]);
    setup.stop().await;
}

/// A clock whose first `wait` lets the provider's destroys succeed again; every wait resolves at once.
struct RecoveringClock {
    adapter: Rc<FakeAdapter>,
    waits: Cell<i64>,
}
#[async_trait(?Send)]
impl BoxClock for RecoveringClock {
    fn now(&self) -> i64 {
        rt::time::now_ms()
    }
    async fn wait(&self, _ms: i64, _signal: AbortSignal) -> Result<()> {
        if self.waits.replace(self.waits.get() + 1) == 0 {
            self.adapter.fail_destroy.replace(None);
        }
        Ok(())
    }
}

/// a clean-up that fails after an instance vanished is tried again, also by the next start
#[rt::test]
async fn a_failed_clean_up_after_a_vanished_instance_is_tried_again() {
    let adapter = FakeAdapter::new(FakeAdapterOptions::default());
    let clock = Rc::new(RecoveringClock { adapter: adapter.clone(), waits: Cell::new(0) });
    let setup = Setup::at(temp_dir("orq-box-life-"), adapter.clone(), move |deps| deps.clock = Some(clock)).await;
    setup.auto_connect(local);
    let vanish = async || {
        setup.temporary("t", 30).await.unwrap();
        let id = adapter.instances.borrow().keys().next().unwrap().clone();
        adapter.instances.borrow_mut().clear();
        adapter.fail_destroy.replace(Some(Error::new("503 from the API")));
        setup.service().reconcile_now().await.unwrap();
        setup.service().settled().await;
        id
    };
    let first = vanish().await;
    assert_eq!(*adapter.destroyed.borrow(), [first.clone()]);

    // The provider keeps failing until the daemon stops.
    let second = vanish().await;
    assert_eq!(*adapter.destroyed.borrow(), [first.clone()]);
    setup.stop().await;
    adapter.fail_destroy.replace(None);
    let restarted = Setup::at(setup.base, adapter.clone(), |_| {}).await;
    restarted.service().settled().await;
    assert_eq!(*adapter.destroyed.borrow(), [first, second]);
    restarted.stop().await;
}

/// with the plugin off, live boxes stay managed: the reconciler still enforces their time limit
#[rt::test]
async fn with_the_plugin_off_time_limits_still_hold() {
    let now = Rc::new(Cell::new(rt::time::now_ms()));
    let clock = now.clone();
    let setup = Setup::new(move |deps| deps.clock = Some(test_clock(Some(Rc::new(move || clock.get()))))).await;
    setup.auto_connect(local);
    let made = setup.temporary("t", 30).await.unwrap();
    setup.test.set_enabled(false);
    now.set(now.get() + 31 * 60_000);
    // Turning the plugin off drops every box's link: the reconciler takes a look.
    setup.hub().disconnect(&made.id);
    let (registry, id) = (setup.service().registry.clone(), made.id.clone());
    until(setup.service(), move || registry.get(&id).is_some_and(|record| record.state == "destroyed")).await;
    setup.service().settled().await;
    assert_eq!(text(&setup.record(&made.id).destroyed_reason), "time-limit");
    assert!(setup.adapter.instances.borrow().is_empty());
    setup.stop().await;
}

/// two appdirs on one provider account never sweep each other's boxes
#[rt::test]
async fn two_appdirs_never_sweep_each_others_boxes() {
    let adapter = FakeAdapter::new(FakeAdapterOptions::default());
    let now = Rc::new(Cell::new(rt::time::now_ms()));
    let read_clock = now.clone();
    let clock = test_clock(Some(Rc::new(move || read_clock.get())));
    let (mine_clock, stage_clock) = (clock.clone(), clock);
    let mine = Setup::at(temp_dir("orq-box-life-"), adapter.clone(), move |deps| deps.clock = Some(mine_clock)).await;
    let stage = Setup::at(temp_dir("orq-box-life-"), adapter.clone(), move |deps| deps.clock = Some(stage_clock)).await;
    mine.auto_connect(local);
    stage.auto_connect(local);
    let made = mine.temporary("t", 600).await.unwrap();
    let staged = stage.temporary("t", 600).await.unwrap();
    stage.service().reconcile_now().await.unwrap();
    mine.service().reconcile_now().await.unwrap();
    now.set(now.get() + 11 * 60_000);
    stage.service().reconcile_now().await.unwrap();
    mine.service().reconcile_now().await.unwrap();
    mine.service().settled().await;
    stage.service().settled().await;
    assert!(adapter.destroyed.borrow().is_empty());
    assert_eq!(adapter.instances.borrow().len(), 2);
    assert_eq!(mine.record(&made.id).state, "ready");
    assert_eq!(stage.record(&staged.id).state, "ready");
    mine.stop().await;
    stage.stop().await;
}

/// new credentials must see the live boxes: another account's key is refused, a rotated key is not
#[rt::test]
async fn new_credentials_must_see_the_live_boxes() {
    let setup = Setup::new(|_| {}).await;
    setup.auto_connect(local);
    let made = setup.temporary("t", 30).await.unwrap();
    let settings = &setup.service().settings;
    let key = |key: &str| json!({ "credentials": { "apiKey": key } });
    let (_, status, message) = refused(settings.set_credentials(setup.adapter.id().as_str(), &key(FakeAdapter::OTHER_ACCOUNT_KEY)).await);
    assert_eq!(status, 409);
    assert!(message.contains("cannot see box"), "{message}");
    assert_eq!(settings.providers_response().providers[0].key_hint.as_deref(), Some("1234"), "the old key is kept");
    setup.service().reconcile_now().await.unwrap();
    assert_eq!(setup.record(&made.id).state, "ready", "not taken for gone");
    let rotated = settings.set_credentials(setup.adapter.id().as_str(), &key(FakeAdapter::ROTATED_KEY)).await.unwrap();
    assert_eq!(rotated.key_hint.as_deref(), Some("5678"));
    setup.stop().await;
}

/// a kind caps lifetimes only when every provider does (Blacksmith Linux next to an uncapped cloud)
#[rt::test]
async fn a_kind_caps_lifetimes_only_when_every_provider_does() {
    let base = temp_dir("orq-box-kind-cap-");
    let uncapped = FakeAdapter::new(FakeAdapterOptions { id: Some(BoxProviderId::Hetzner), ..Default::default() });
    let capped = FakeAdapter::new(FakeAdapterOptions { id: Some(BoxProviderId::Vultr), max_lifetime_minutes: Some(7200), ..Default::default() });
    let TestService { service, hub, .. } =
        test_box_service(TestServiceOptions { adapters: vec![uncapped.clone(), capped.clone()], ..TestServiceOptions::new(base.path()) });
    service.start().await;
    hub.auto_connect.replace(Some(Rc::new(local)));
    let linux_cap = || async {
        let kinds = service.settings.kinds(None).await;
        kinds.into_iter().find(|entry| entry.kind == BoxKind::Linux).unwrap().max_lifetime_minutes
    };

    connect_provider(&service, &capped).await.unwrap();
    assert_eq!(linux_cap().await, Some(7200));
    connect_provider(&service, &uncapped).await.unwrap();
    service.settings.invalidate_offers(BoxProviderId::Hetzner);
    assert_eq!(linux_cap().await, None);

    // The capped provider's own boxes keep their deadline.
    let request = CreateTemporaryBoxRequest { provider: Some(BoxProviderId::Vultr), ..temporary("thread-1", 7200, "x") };
    let made = service.create_temporary_box(request).await.unwrap();
    assert_eq!(made.provider, BoxProviderId::Vultr);
    assert!(made.deadline_at.is_some());
    service.stop().await;
}

/// a device-host box runs create, connect, the device service's `devices` step and ready
#[rt::test]
async fn a_device_host_box_runs_the_devices_step() {
    let setup = Setup::new(|_| {}).await;
    setup.auto_connect(local);
    let prepared: Rc<RefCell<Vec<String>>> = Rc::default();
    let boxes = prepared.clone();
    setup.service().set_device_host_preparer(Some(Rc::new(move |input| {
        let boxes = boxes.clone();
        Box::pin(async move {
            assert_eq!(input.connection.box_id(), input.box_id);
            (input.log)("Installing the device tools…");
            boxes.borrow_mut().push(input.box_id);
            Ok(())
        })
    })));
    let made = setup.service().start_device_host_box(device_host(setup.adapter.id(), "  iPhone   simulators ")).await.unwrap();
    let shown = rt::json::to_value(&made);
    assert_eq!(shown["purpose"], "device-host");
    assert_eq!(shown["threadId"], Value::Null);
    assert_eq!(shown["purposeNote"], "iPhone simulators");
    setup.service().settled().await;
    assert_eq!(rt::json::to_value(&setup.service().registry.summary(&made.id).unwrap().state), "ready");
    assert_eq!(step(&setup.record(&made.id), "devices").state, "done");
    assert_eq!(*prepared.borrow(), [made.id.clone()]);
    assert_eq!(rt::json::to_value(&setup.adapter.creates.borrow()[0].prepare), "devices");
    let log = setup.service().setup_log(&made.id).await.unwrap();
    assert!(log.contains("[devices] Installing the device tools…"), "{log}");

    // Destroyed with the device service's own reason line.
    let idle = "Idle: no device for 20 min (Settings → Devices).";
    let destroyed = setup.service().destroy_box(&made.id, BoxDestroyedReason::Deleted, Some(idle)).await.unwrap();
    assert_eq!(destroyed.state_reason.as_deref(), Some(idle));
    setup.stop().await;
}

/// a device-host box whose `devices` step fails is torn down; without a preparer the step is skipped
#[rt::test]
async fn a_failed_devices_step_tears_the_box_down() {
    let setup = Setup::new(|_| {}).await;
    setup.auto_connect(local);
    setup.service().set_device_host_preparer(Some(Rc::new(|_| Box::pin(async { Err(Error::new("Node.js 22 or newer is missing")) }))));
    let failed = setup.service().start_device_host_box(device_host(setup.adapter.id(), "x")).await.unwrap();
    setup.service().settled().await;
    let record = setup.record(&failed.id);
    assert_eq!(record.state, "destroyed");
    assert_eq!(text(&record.destroyed_reason), "provisioning-failed");
    assert!(text(&record.state_reason).contains("Node.js 22 or newer is missing"), "{:?}", record.state_reason);

    setup.service().set_device_host_preparer(None);
    let skipped = setup.service().start_device_host_box(device_host(setup.adapter.id(), "x")).await.unwrap();
    setup.service().settled().await;
    assert_eq!(rt::json::to_value(&setup.service().registry.summary(&skipped.id).unwrap().state), "ready");
    assert_eq!(step(&setup.record(&skipped.id), "devices").state, "skipped");
    let (.., message) = refused(setup.service().start_device_host_box(device_host(BoxProviderId::Byo, "x")).await);
    assert!(message.contains("own machines"), "{message}");
    setup.stop().await;
}
