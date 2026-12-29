//! Port of apps/daemon/src/boxes/temporary/tools.test.ts
//!
//! The temporary-box backend over `local_box_connection()` and an in-memory box service, with a
//! manual clock (no sleeps). It lives here because it needs the box disk double. Every test has its own directory.
use crate::boxes::remote::fs::test_box::{BoxDiskConnection, BoxDiskOptions, FakeBoxRegistryOptions, box_disk_connection, fake_box_registry};
use async_trait::async_trait;
use orq_api_5::api_pkg::{
    AgentPrincipal, BoxChannelKind, BoxDestroyedReason, BoxForwardSpec, BoxOs, BoxProviderId, BoxPurpose, BoxSetupStep, BoxSetupStepId,
    BoxSetupStepState, BoxState, BoxSummary, BoxSysInfo, CallerPrincipal, TemporaryBoxDestroyReason,
};
use orq_boxes_1::boxes::contracts::{
    BoxChannelHandler, BoxConnection, BoxFileData, BoxForwardOutcome, BoxHostForward, BoxHub, BoxProcess, BoxProcessEvents, BoxRawRequestHandler,
    BoxRegistry,
    BoxSetForwardsOptions, BoxWaitConnectedOptions, ProjectLocation,
};
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, LocalBoxConnection, LocalBoxConnectionOptions, local_box_connection, local_sys_info};
use orq_boxes_temporary_1::boxes::temporary::contract::{
    BoxBackgroundResult, BoxExecRequest, BoxExecResult, BoxForegroundResult, BoxShell, BoxTransferKind, BoxTransferRequest, BoxTransferResult,
    CreateTemporaryBoxInput, TemporaryBoxSsh, TemporaryBoxSshAlias, TemporaryBoxes,
};
use orq_boxes_temporary_1::boxes::temporary::project_forwards::{ProjectBoxForwards, ProjectBoxForwardsDeps};
use orq_boxes_temporary_1::boxes::temporary::testing::{FakeForwardingHub, FakeTemporaryBoxes, ManualClock, box_summary};
use orq_boxes_temporary_1::boxes::temporary::tools::{
    BoxCallOptions, BoxOutcome, BoxRefusal, BoxShellArgv, EXEC_STDOUT_TAIL_BYTES, KILL_GRACE_MS, TemporaryBoxTools, TemporaryBoxToolsDeps,
    TemporaryBoxesConnection, box_path_for, shell_argv,
};
use orq_config_3::config_pkg::{StoredBox, StoredBoxProject};
use rt::abort::{AbortController, AbortSignal};
use rt::console::Logger;
use rt::events::{Emitter, Subscription};
use rt::fs::sync;
use rt::fs::{MkdirOptions, WatchOptions, WriteFileOptions};
use rt::net::{ServerOptions, Socket, connected, create_server};
use rt::process::{SIGKILL, Signal, SpawnSyncOptions, exec_file_sync, exec_file_sync_bytes};
use rt::promise::Deferred;
use rt::stream::{Bytes, PassThrough, Readable, Writable, generator};
use rt::testing::{TempDir, temp_dir};
use rt::{Error, Promise, Result};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fmt::Debug;
use std::rc::Rc;

fn mkdirs(path: &str) {
    sync::mkdir(path, MkdirOptions::RECURSIVE).unwrap();
}
fn write(path: &str, text: &str) {
    sync::write_file(path, text).unwrap();
}
fn write_exec(path: &str, text: &str) {
    sync::write_file_with(path, text, WriteFileOptions { mode: 0o755, ..Default::default() }).unwrap();
}
fn link(target: &str, path: &str) {
    sync::symlink(target, path).unwrap();
}
fn read(path: &str) -> String {
    sync::read_file_to_string(path).unwrap()
}
fn names(dir: &str) -> Vec<String> {
    let mut names = sync::readdir(dir).unwrap();
    names.sort();
    names
}
fn staging_in(dir: &str) -> Vec<String> {
    names(dir).into_iter().filter(|name| name.starts_with(".orq-download-")).collect()
}
/// `ref: refs/heads/main`, as a git directory's HEAD reads.
const HEAD: &str = "ref: refs/heads/main\n";

/// A hub that only answers `get`.
struct GetHub(HashMap<&'static str, Rc<dyn BoxConnection>>);
#[async_trait(?Send)]
impl BoxHub for GetHub {
    fn get(&self, box_id: &str) -> Option<Rc<dyn BoxConnection>> {
        self.0.get(box_id).cloned()
    }
    async fn wait_connected(&self, _: &str, _: BoxWaitConnectedOptions) -> Result<Rc<dyn BoxConnection>> {
        Err(Error::new("not modelled"))
    }
    async fn issue_bootstrap_token(&self, _: &str, _: i64) -> Result<String> {
        Err(Error::new("not modelled"))
    }
    async fn revoke(&self, _: &str) -> Result<()> {
        Err(Error::new("not modelled"))
    }
    async fn set_forwards(&self, _: &str, _: Vec<BoxForwardSpec>, _: BoxSetForwardsOptions) -> Result<Vec<BoxForwardOutcome>> {
        Err(Error::new("not modelled"))
    }
    fn handle_raw(&self, _: &str, _: BoxRawRequestHandler) {}
    fn handle_channel(&self, _: BoxChannelKind, _: BoxChannelHandler) {}
    fn on_connection_change(&self, _: Rc<dyn Fn(&str, bool)>) -> Subscription {
        Subscription::new(|| ())
    }
}
fn no_hub() -> Rc<GetHub> {
    Rc::new(GetHub(HashMap::new()))
}

/// Keeps the warnings.
#[derive(Default)]
struct Warnings(RefCell<Vec<String>>);
impl Logger for Warnings {
    fn warn(&self, line: &str) {
        self.0.borrow_mut().push(line.to_owned());
    }
}

struct World {
    boxes: Rc<FakeTemporaryBoxes>,
    tools: Rc<TemporaryBoxTools>,
    clock: Rc<ManualClock>,
    connection: Rc<LocalBoxConnection>,
    open: Rc<RefCell<HashSet<&'static str>>>,
    warnings: Rc<Warnings>,
    /// Every process started in the local "box": anything still running is killed at the end.
    started: Rc<RefCell<Vec<Rc<dyn BoxProcess>>>>,
    dirs: Dirs,
}
impl Drop for World {
    fn drop(&mut self) {
        for process in self.started.borrow().iter() {
            process.kill(Some(SIGKILL));
        }
    }
}
/// The directories of one test: the project, another one, and the temporary box's home.
struct Dirs {
    root: String,
    project: String,
    other: String,
    box_home: String,
    _temp: TempDir,
}
impl Dirs {
    fn new() -> Self {
        let temp = temp_dir("boxes-temporary-");
        let root = sync::realpath(temp.path()).unwrap();
        let dirs = Self {
            project: format!("{root}/workspaces/acme/game"),
            other: format!("{root}/workspaces/acme/other"),
            box_home: format!("{root}/box"),
            root,
            _temp: temp,
        };
        for dir in [&dirs.project, &dirs.other, &dirs.box_home] {
            mkdirs(dir);
        }
        dirs
    }
}
fn agent_of(thread_id: &str, project_path: &str) -> CallerPrincipal {
    CallerPrincipal::Agent(AgentPrincipal {
        thread_id: thread_id.into(),
        project_path: project_path.into(),
        agent: Some("claude".into()),
        title: Some("Game".into()),
        exchange: None,
    })
}
const USER: CallerPrincipal = CallerPrincipal::User;
const EXTERNAL: CallerPrincipal = CallerPrincipal::External { credential_id: None };
fn by(principal: CallerPrincipal) -> BoxCallOptions {
    BoxCallOptions { principal: Some(principal), signal: None }
}
fn abortable(principal: CallerPrincipal, signal: AbortSignal) -> BoxCallOptions {
    BoxCallOptions { principal: Some(principal), signal: Some(signal) }
}

/// `world({connect: false})`.
fn unconnected_world(dirs: Dirs) -> World {
    let boxes = FakeTemporaryBoxes::new()
        .add(box_summary(|summary| summary.id = "box-a".into()))
        .add(box_summary(|summary| {
            summary.id = "box-b".into();
            summary.thread_id = Some("chat-b".into());
        }))
        .add(project_summary("box-p"));
    let clock = ManualClock::new();
    let connection = local_box_connection(LocalBoxConnectionOptions {
        box_id: Some("box-a".into()),
        sys: BoxSysInfoOverrides { home: Some(dirs.box_home.clone()), ..Default::default() },
        ..Default::default()
    });
    let started: Rc<RefCell<Vec<Rc<dyn BoxProcess>>>> = Rc::default();
    let (exec, kept) = (connection.exec.borrow().clone(), started.clone());
    connection.exec.replace(Rc::new(move |options| {
        let process = exec(options)?;
        kept.borrow_mut().push(process.clone());
        Ok(process)
    }));
    let open = Rc::new(RefCell::new(HashSet::from(["chat-a", "chat-b"])));
    let (known, next, warnings) = (open.clone(), Cell::new(0), Rc::<Warnings>::default());
    let tools = TemporaryBoxTools::new(TemporaryBoxToolsDeps {
        clock: Some(clock.clone()),
        is_chat_open: Some(Rc::new(move |id| known.borrow().contains(id))),
        new_id: Some(Rc::new(move || {
            next.set(next.get() + 1);
            format!("id{}", next.get())
        })),
        logger: Some(warnings.clone()),
    });
    World { boxes, tools, clock, connection, open, warnings, started, dirs }
}
fn project_summary(id: &str) -> BoxSummary {
    box_summary(|summary| {
        summary.id = id.into();
        summary.purpose = BoxPurpose::Project;
        summary.thread_id = None;
    })
}
/// `world({registry})`.
fn world_with(dirs: Dirs, registry: Option<Rc<dyn BoxRegistry>>) -> World {
    let world = unconnected_world(dirs);
    let hub = GetHub(HashMap::from([("box-a", world.connection.clone() as Rc<dyn BoxConnection>), ("box-b", world.connection.clone())]));
    world.tools.connect(TemporaryBoxesConnection { registry, ..TemporaryBoxesConnection::new(world.boxes.clone(), Rc::new(hub)) });
    world
}
fn world() -> World {
    world_with(Dirs::new(), None)
}

impl World {
    /// `agent()`.
    fn agent(&self) -> CallerPrincipal {
        agent_of("chat-a", &self.dirs.project)
    }
    fn agent_b(&self) -> CallerPrincipal {
        agent_of("chat-b", &self.dirs.project)
    }
    fn at_box(&self, path: &str) -> String {
        format!("{}/{path}", self.dirs.box_home)
    }
    fn at_project(&self, path: &str) -> String {
        format!("{}/{path}", self.dirs.project)
    }
    async fn create(&self, principal: CallerPrincipal, body: Value) -> BoxOutcome<BoxSummary> {
        self.tools.create(&principal, &body).await
    }
    async fn destroy(&self, principal: CallerPrincipal, box_id: &str) -> BoxOutcome<BoxSummary> {
        self.tools.destroy(&principal, box_id, TemporaryBoxDestroyReason::Agent).await
    }
    /// `tools.waitReady(id, 60_000, …)`, already running.
    fn wait_ready(&self, box_id: &str, options: BoxCallOptions) -> Promise<BoxOutcome<BoxSummary>> {
        let (tools, id) = (self.tools.clone(), box_id.to_owned());
        rt::spawn(async move { tools.wait_ready(&id, 60_000, options).await })
    }
    /// `tools.exec("box-a", …)`, already running.
    fn exec(&self, request: BoxExecRequest, options: BoxCallOptions) -> Promise<BoxOutcome<BoxExecResult>> {
        let tools = self.tools.clone();
        rt::spawn(async move { tools.exec("box-a", request, options).await })
    }
    async fn upload_as(&self, principal: CallerPrincipal, local: &str, remote: &str) -> BoxOutcome<BoxTransferResult> {
        let request = BoxTransferRequest { local_path: local.into(), remote_path: remote.into() };
        self.tools.upload("box-a", request, by(principal)).await.unwrap()
    }
    async fn upload(&self, local: &str, remote: &str) -> BoxOutcome<BoxTransferResult> {
        self.upload_as(self.agent(), local, remote).await
    }
    async fn download_as(&self, principal: CallerPrincipal, remote: &str, local: &str) -> BoxOutcome<BoxTransferResult> {
        let request = BoxTransferRequest { local_path: local.into(), remote_path: remote.into() };
        self.tools.download("box-a", request, by(principal)).await.unwrap()
    }
    async fn download(&self, remote: &str, local: &str) -> BoxOutcome<BoxTransferResult> {
        self.download_as(self.agent(), remote, local).await
    }
    fn destroyed(&self) -> Vec<String> {
        self.boxes.destroyed.borrow().iter().map(|entry| format!("{}:{}", entry.box_id, entry.reason.as_str())).collect()
    }
}

/// The refusal, which must have `code`.
#[track_caller]
fn refused<T: Debug>(outcome: BoxOutcome<T>, code: &str) -> BoxRefusal {
    let refusal = outcome.expect_err("not refused");
    assert_eq!(refusal.code, code, "{}", refusal.message);
    refusal
}
fn ids(boxes: &[BoxSummary]) -> Vec<&str> {
    boxes.iter().map(|summary| summary.id.as_str()).collect()
}
fn sh(command: &str, timeout_seconds: i64, background: bool) -> BoxExecRequest {
    BoxExecRequest { command: command.into(), shell: Some(BoxShell::Sh), cwd: None, timeout_seconds, background }
}
fn quick(command: &str) -> BoxExecRequest {
    BoxExecRequest { command: command.into(), timeout_seconds: 5, ..Default::default() }
}
#[track_caller]
fn foreground(outcome: BoxOutcome<BoxExecResult>) -> BoxForegroundResult {
    match outcome.unwrap() {
        BoxExecResult::Foreground(result) => result,
        BoxExecResult::Background(result) => panic!("{result:?}"),
    }
}
#[track_caller]
fn background(outcome: BoxOutcome<BoxExecResult>) -> BoxBackgroundResult {
    match outcome.unwrap() {
        BoxExecResult::Background(result) => result,
        BoxExecResult::Foreground(result) => panic!("{result:?}"),
    }
}

// Ownership

/// "ownership: a chat reaches only its own temporary boxes; a person reaches all; external callers none"
#[rt::test]
async fn a_chat_reaches_only_its_own_boxes() {
    let w = world();
    assert_eq!(ids(&w.tools.list(&w.agent(), None).unwrap()), ["box-a"]);
    assert_eq!(ids(&w.tools.list(&USER, None).unwrap()), ["box-a", "box-b"], "project boxes are never temporary boxes");
    assert_eq!(ids(&w.tools.list(&USER, Some("chat-b")).unwrap()), ["box-b"]);
    assert!(w.tools.list(&EXTERNAL, None).is_err());

    // Another chat's box, a project box and an unknown id read the same.
    for id in ["box-b", "box-p", "nope"] {
        assert_eq!(refused(w.tools.get(&w.agent(), id), "BOX_NOT_FOUND").status, 404, "{id}");
        refused(w.tools.exec(id, quick("true"), by(w.agent())).await, "BOX_NOT_FOUND");
        refused(w.destroy(w.agent(), id).await, "BOX_NOT_FOUND");
        refused(w.tools.forward_port(id, 80, by(w.agent())).await.unwrap(), "BOX_NOT_FOUND");
        refused(w.tools.job_output(id, "job-x", 0, by(w.agent())).await, "BOX_NOT_FOUND");
    }
    assert!(w.tools.get(&USER, "box-b").is_ok());
    refused(w.tools.get(&EXTERNAL, "box-a"), "PERMISSION_DENIED");
}

/// "until the box service connects, everything answers BOXES_DISABLED and the tools are not available"
#[rt::test]
async fn disabled_until_the_box_service_connects() {
    let w = unconnected_world(Dirs::new());
    assert!(!w.tools.available());
    assert_eq!(refused(w.tools.list(&w.agent(), None), "BOXES_DISABLED").status, 503);
    let changes = Rc::new(Cell::new(0));
    let seen = changes.clone();
    w.tools.on_availability_change(move || seen.set(seen.get() + 1));
    let connection = w.tools.connect(TemporaryBoxesConnection::new(w.boxes.clone(), no_hub()));
    assert!(w.tools.available());
    connection.off();
    assert!(!w.tools.available());
    assert_eq!(changes.get(), 2);
    assert_eq!(w.boxes.listener_count(), 0, "the disconnect unsubscribes from box changes");
}

// Create, destroy, readiness

fn create_body() -> Value {
    json!({ "kind": "linux", "provider": "hetzner", "size": "cx22", "region": "fsn1", "lifetimeMinutes": 120, "purposeNote": "build on Linux" })
}
fn create_body_with(key: &str, value: Value) -> Value {
    let mut body = create_body();
    body[key] = value;
    body
}

/// "create: agent principals only, validated, owned by the calling chat"
#[rt::test]
async fn create_is_for_agents_and_validated() {
    let w = world();
    assert_eq!(w.create(USER, create_body()).await.unwrap_err().status, 403);
    refused(w.create(w.agent(), create_body_with("lifetimeMinutes", json!(5))).await, "BOX_INVALID_REQUEST");
    refused(w.create(w.agent(), create_body_with("provider", json!("aws"))).await, "BOX_INVALID_REQUEST");
    let created = w.create(w.agent(), create_body()).await.unwrap();
    assert_eq!(created.thread_id.as_deref(), Some("chat-a"));
    let input = CreateTemporaryBoxInput {
        thread_id: "chat-a".into(),
        kind: orq_api_5::api_pkg::BoxKind::Linux,
        provider: Some(BoxProviderId::Hetzner),
        size: Some("cx22".into()),
        region: Some("fsn1".into()),
        image: None,
        lifetime_minutes: 120,
        purpose_note: "build on Linux".into(),
    };
    assert_eq!(w.boxes.created.borrow().last(), Some(&input));
    // A service refusal with a box error code passes its message through; anything else is generic.
    w.boxes.create_error.replace(Some(Error::new("Hetzner is not set up.").with_code("BOX_PROVIDER_NOT_CONFIGURED")));
    let refusal = refused(w.create(w.agent(), create_body()).await, "BOX_PROVIDER_NOT_CONFIGURED");
    assert_eq!((refusal.message.as_str(), refusal.status), ("Hetzner is not set up.", 409));
    w.boxes.create_error.replace(Some(Error::new("socket hang up at /secret/path")));
    let failed = refused(w.create(w.agent(), create_body()).await, "INTERNAL");
    assert!(!failed.message.contains("/secret/path"), "{}", failed.message);
}

/// "create: a closed chat gets no box; a chat closing while its box is created has it destroyed (chat-closed)"
#[rt::test]
async fn a_closed_chat_gets_no_box() {
    let w = world();
    w.open.borrow_mut().remove("chat-b");
    refused(w.create(w.agent_b(), create_body()).await, "THREAD_NOT_FOUND");
    assert_eq!(w.boxes.created.borrow().len(), 0);
    let open = w.open.clone();
    w.boxes.on_create.replace(Some(Rc::new(move || {
        open.borrow_mut().remove("chat-a");
    })));
    refused(w.create(w.agent(), create_body()).await, "THREAD_NOT_FOUND");
    assert_eq!(w.destroyed(), ["tmp-1:chat-closed"]);
}

/// "destroy: waits for the service, idempotent, and the reason is the agent's"
#[rt::test]
async fn destroy_is_idempotent() {
    let w = world();
    assert_eq!(w.destroy(w.agent(), "box-a").await.unwrap().state, BoxState::Destroyed);
    assert_eq!(w.destroyed(), ["box-a:agent"]);
    w.destroy(w.agent(), "box-a").await.unwrap();
    assert_eq!(w.destroyed().len(), 1, "an already destroyed box is not destroyed again");
}

/// "waitReady: resolves on the change that makes the box ready; fails on destroy, the deadline, or abort"
#[rt::test]
async fn wait_ready_follows_the_box() {
    let w = world();
    let id = w.create(w.agent(), create_body()).await.unwrap().id;
    let waiting = w.wait_ready(&id, by(w.agent()));
    w.boxes.update(&id, |record| {
        record.state = BoxState::Provisioning;
        record.state_reason = Some("Connecting…".into());
    });
    w.boxes.update(&id, |record| {
        record.state = BoxState::Ready;
        record.connected = true;
    });
    assert_eq!(waiting.await.unwrap().state, BoxState::Ready);
    assert_eq!(w.clock.pending().len(), 0, "the deadline timer is cleared");

    let second = w.create(w.agent(), create_body()).await.unwrap().id;
    let failing = w.wait_ready(&second, by(w.agent()));
    w.boxes.update(&second, |record| {
        record.state = BoxState::Destroyed;
        record.state_reason = Some("Vultr refused the image".into());
    });
    let failed = refused(failing.await, "BOX_PROVISIONING_FAILED");
    assert!(failed.message.contains("Vultr refused the image"), "{}", failed.message);

    // The teardown's state reason ("Destroying…") is no reason: the failed step's message is.
    let stock = w.create(w.agent(), create_body()).await.unwrap().id;
    let out_of_stock = w.wait_ready(&stock, by(w.agent()));
    let step = |id, label: &str, state, message: Option<&str>| BoxSetupStep {
        id,
        label: label.into(),
        state,
        started_at: None,
        finished_at: None,
        message: message.map(str::to_owned),
    };
    let no_stock = "RunPod: There are no longer any instances available.";
    w.boxes.update(&stock, |record| {
        record.state = BoxState::Destroying;
        record.state_reason = Some("Destroying…".into());
        record.setup = vec![
            step(BoxSetupStepId::Create, "Create the machine", BoxSetupStepState::Failed, Some(no_stock)),
            step(BoxSetupStepId::Connect, "Wait for orq-agent to connect", BoxSetupStepState::Pending, None),
        ];
    });
    let stock_failed = out_of_stock.await.unwrap_err();
    assert_eq!(stock_failed.message, "The box did not start: Create the machine: RunPod: There are no longer any instances available.");

    let third = w.create(w.agent(), create_body()).await.unwrap().id;
    let timing = w.wait_ready(&third, by(w.agent()));
    w.clock.advance(60_000);
    refused(timing.await, "BOX_NOT_READY");

    let controller = AbortController::new();
    let aborting = w.wait_ready(&third, abortable(w.agent(), controller.signal()));
    controller.abort();
    refused(aborting.await, "CANCELLED");
    // Another chat cannot wait on it.
    refused(w.wait_ready(&third, by(w.agent_b())).await, "BOX_NOT_FOUND");
}

#[derive(Default)]
struct IssuedSsh {
    issued: RefCell<HashMap<String, TemporaryBoxSshAlias>>,
    settles: Cell<i64>,
}
#[async_trait(?Send)]
impl TemporaryBoxSsh for IssuedSsh {
    fn alias_for(&self, thread_id: &str, box_id: &str) -> Option<TemporaryBoxSshAlias> {
        self.issued.borrow().get(&format!("{thread_id}/{box_id}")).cloned()
    }
    async fn settled(&self, thread_id: &str, box_id: &str) -> Result<Option<TemporaryBoxSshAlias>> {
        self.settles.set(self.settles.get() + 1);
        // Issued while the box became ready: the answer waits for it.
        let alias = TemporaryBoxSshAlias { alias: "orq-box-a".into(), command: "ssh -F /h/.ssh/orquester/box-a.conf orq-box-a".into() };
        self.issued.borrow_mut().insert("chat-a/box-a".into(), alias);
        Ok(self.alias_for(thread_id, box_id))
    }
}

/// "agent SSH: the ready answer and the owner chat's list carry its alias and command; another chat's and a person's do not"
#[rt::test]
async fn the_owner_chat_reads_its_ssh_alias() {
    let w = unconnected_world(Dirs::new());
    let ssh = Rc::<IssuedSsh>::default();
    w.tools.connect(TemporaryBoxesConnection { ssh: Some(ssh.clone()), ..TemporaryBoxesConnection::new(w.boxes.clone(), no_hub()) });
    w.boxes.update("box-a", |record| record.state = BoxState::Provisioning);
    let waiting = w.wait_ready("box-a", by(w.agent()));
    w.boxes.update("box-a", |record| record.state = BoxState::Ready);
    let ready = waiting.await.unwrap();
    assert_eq!(ssh.settles.get(), 1);
    assert_eq!(ready.ssh_alias.as_deref(), Some("orq-box-a"));
    assert_eq!(ready.ssh_command.as_deref(), Some("ssh -F /h/.ssh/orquester/box-a.conf orq-box-a"));

    let aliases = |principal: &CallerPrincipal| -> Vec<(String, Option<String>)> {
        w.tools.list(principal, None).unwrap().into_iter().map(|summary| (summary.id, summary.ssh_alias)).collect()
    };
    assert_eq!(aliases(&w.agent()), [("box-a".into(), Some("orq-box-a".into()))]);
    assert_eq!(aliases(&w.agent_b()), [("box-b".into(), None)]);
    assert!(aliases(&USER).iter().all(|(_, alias)| alias.is_none()));
}

/// "operations need a ready, connected box"
#[rt::test]
async fn operations_need_a_ready_connected_box() {
    let w = world();
    w.boxes.update("box-a", |record| record.state = BoxState::Unreachable);
    let unreachable = refused(w.exec(quick("true"), by(w.agent())).await, "BOX_NOT_READY");
    assert!(unreachable.message.contains("unreachable"), "{}", unreachable.message);
    w.boxes.update("box-a", |record| record.state = BoxState::Ready);
    w.connection.set_connected(false);
    refused(w.exec(quick("true"), by(w.agent())).await, "BOX_NOT_READY");
}

// Exec

/// "shells: bash by default on Linux and macOS, PowerShell on Windows; cmd only on Windows"
#[rt::test]
async fn shells_and_box_paths() {
    let argv = |command: &str, args: &[&str]| Some(BoxShellArgv { command: command.into(), args: args.iter().map(|arg| (*arg).to_owned()).collect() });
    assert_eq!(shell_argv(BoxShell::Bash, BoxOs::Linux, "make"), argv("bash", &["-lc", "make"]));
    assert_eq!(shell_argv(BoxShell::Sh, BoxOs::Darwin, "ls"), argv("sh", &["-c", "ls"]));
    let ps = shell_argv(BoxShell::Powershell, BoxOs::Win32, "dir").unwrap();
    assert_eq!(ps.command, "powershell.exe");
    assert!(ps.args.last().unwrap().ends_with("; dir"));
    assert_eq!(shell_argv(BoxShell::Powershell, BoxOs::Linux, "dir").unwrap().command, "pwsh");
    assert_eq!(shell_argv(BoxShell::Cmd, BoxOs::Win32, "dir"), argv("cmd.exe", &["/d", "/s", "/c", "dir"]));
    assert_eq!(shell_argv(BoxShell::Cmd, BoxOs::Linux, "dir"), None);

    let sys = |os, home: &str| -> BoxSysInfo { local_sys_info(BoxSysInfoOverrides { os: Some(os), home: Some(home.into()), ..Default::default() }) };
    let (linux, windows) = (sys(BoxOs::Linux, "/root"), sys(BoxOs::Win32, "C:\\Users\\orq"));
    assert_eq!(box_path_for(&linux, Some("work/x")).as_deref(), Some("/root/work/x"));
    assert_eq!(box_path_for(&linux, Some("~/a")).as_deref(), Some("/root/a"));
    assert_eq!(box_path_for(&linux, Some("/opt/a")).as_deref(), Some("/opt/a"));
    assert_eq!(box_path_for(&windows, Some("work/x")).as_deref(), Some("C:\\Users\\orq\\work\\x"));
    assert_eq!(box_path_for(&windows, Some("D:\\build")).as_deref(), Some("D:\\build"));
    assert_eq!(box_path_for(&linux, None).as_deref(), Some("/root"));
    assert_eq!(box_path_for(&linux, Some("a\0b")), None);
}

/// "foreground exec: exit code, both streams, cwd in the box"
#[rt::test]
async fn foreground_exec_answers_the_exit_and_both_streams() {
    let w = world();
    mkdirs(&w.at_box("work"));
    let request = BoxExecRequest { cwd: Some("work".into()), ..sh("pwd; echo out; echo err >&2; exit 3", 30, false) };
    let result = foreground(w.exec(request, by(w.agent())).await);
    assert_eq!(result.exit_code, Some(3));
    assert_eq!(result.stdout.text, format!("{}\nout\n", w.at_box("work")));
    assert_eq!(result.stderr.text, "err\n");
    assert!(!result.timed_out);
    assert!(!result.connection_lost);
}

/// "foreground exec: the returned output is capped on a UTF-8 boundary with the total byte count"
#[rt::test]
async fn foreground_exec_caps_its_output() {
    let w = world();
    let command = r#"awk 'BEGIN { for (i=0; i<50000; i++) printf "é"; printf "END" }'"#;
    let result = foreground(w.exec(sh(command, 30, false), by(w.agent())).await);
    assert_eq!(result.stdout.bytes, 100_003);
    assert!(result.stdout.truncated);
    // The 24 KiB cut falls inside a two-byte é, so its continuation byte is discarded.
    assert_eq!(result.stdout.text.len(), EXEC_STDOUT_TAIL_BYTES - 1);
    assert!(rt::re!("^é+END$").test(&result.stdout.text));
}

/// "foreground exec: the timeout stops the command (SIGTERM, then SIGKILL after a grace)"
#[rt::test]
async fn foreground_exec_stops_at_its_timeout() {
    let w = world();
    let running = w.exec(sh("trap '' TERM; echo started; while :; do :; done", 7, false), by(w.agent()));
    assert_eq!(w.clock.pending(), [7_000]);
    // The trap is set once it printed.
    let stdout = w.started.borrow().last().unwrap().stdout();
    stdout.once_data().await.unwrap();
    w.clock.fire(7_000);
    // The trap ignores SIGTERM: the grace timer's SIGKILL ends it.
    assert_eq!(w.clock.pending(), [KILL_GRACE_MS]);
    w.clock.fire(KILL_GRACE_MS);
    let result = foreground(running.await);
    assert!(result.timed_out);
    assert_eq!(result.signal.as_deref(), Some("SIGKILL"));
}

/// "foreground exec: aborting the call stops the command"
#[rt::test]
async fn foreground_exec_stops_when_aborted() {
    let w = world();
    let controller = AbortController::new();
    let running = w.exec(sh("exec sleep 600", 700, false), abortable(w.agent(), controller.signal()));
    controller.abort();
    refused(running.await, "CANCELLED");
}

/// "foreground exec: a shell that does not exist in the box is a clear refusal"
#[rt::test]
async fn foreground_exec_refuses_a_missing_shell() {
    let w = world();
    refused(w.exec(BoxExecRequest { shell: Some(BoxShell::Cmd), ..quick("dir") }, by(w.agent())).await, "INVALID_ARGUMENT");
}

// Background jobs

/// "background jobs: a job id at once, output and exit read later (event-driven wait), the box buffer released"
#[rt::test]
async fn a_background_job_is_read_later() {
    let w = world();
    let job_id = background(w.exec(sh("echo one; echo two >&2; exit 4", 600, true), by(w.agent())).await).job_id;
    assert!(job_id.starts_with("job-"), "{job_id}");
    let finished = w.tools.job_output("box-a", &job_id, 600_000, by(w.agent())).await.unwrap();
    assert!(!finished.running);
    assert_eq!(finished.exit_code, Some(4));
    assert!(finished.output.text.contains("one\n") && finished.output.text.contains("two\n"), "{}", finished.output.text);
    assert_eq!(finished.output.bytes, 8);
    assert!(w.connection.calls.borrow().iter().any(|call| call.method == "proc.release" && call.params["procId"] == job_id.as_str()));
    // Another chat cannot read it; an unknown job id is refused.
    refused(w.tools.job_output("box-a", &job_id, 0, by(w.agent_b())).await, "BOX_NOT_FOUND");
    refused(w.tools.job_output("box-a", "job-unknown", 0, by(w.agent())).await, "JOB_NOT_FOUND");
}

/// "background jobs: a job is forgotten when its box is destroyed"
#[rt::test]
async fn a_background_job_goes_with_its_box() {
    let w = world();
    let job_id = background(w.exec(sh("exec sleep 600", 600, true), by(w.agent())).await).job_id;
    let (tools, options) = (w.tools.clone(), by(w.agent()));
    let waiting = rt::spawn(async move { tools.job_output("box-a", &job_id, 600_000, options).await });
    w.destroy(w.agent(), "box-a").await.unwrap();
    let result = waiting.await.unwrap();
    assert!(!result.running);
    assert_eq!(result.lost.as_deref(), Some("The box was destroyed."));
    assert_eq!(w.boxes.get("box-a").unwrap().state, BoxState::Destroyed);
    // The local double runs real processes: the one left behind is killed at the end (`started`).
}

/// "background jobs: turning the box tools off answers a call that waits for one"
#[rt::test]
async fn a_waiting_call_is_answered_when_the_tools_go_off() {
    let w = unconnected_world(Dirs::new());
    let hub = GetHub(HashMap::from([("box-a", w.connection.clone() as Rc<dyn BoxConnection>)]));
    let connected = w.tools.connect(TemporaryBoxesConnection::new(w.boxes.clone(), Rc::new(hub)));
    let job_id = background(w.exec(sh("exec sleep 600", 600, true), by(w.agent())).await).job_id;
    let (tools, options) = (w.tools.clone(), by(w.agent()));
    let waiting = rt::spawn(async move { tools.job_output("box-a", &job_id, 600_000, options).await });
    connected.off();
    let result = waiting.await.unwrap();
    assert!(!result.running);
    let lost = result.lost.unwrap_or_default();
    assert!(lost.starts_with("The daemon stopped following the job"), "{lost}");
}

/// "background jobs: starts made at once share the box's limit"
#[rt::test]
async fn starts_made_at_once_share_the_limit() {
    let w = world();
    let starts: Vec<_> = (0..17).map(|_| w.exec(sh("exec sleep 600", 600, true), by(w.agent()))).collect();
    let mut refusals = Vec::new();
    for start in starts {
        refusals.extend(start.await.err().map(|refusal| refusal.code));
    }
    assert_eq!(refusals, ["JOB_LIMIT"]);
}

/// A job's replay from the box's buffer.
struct Replay {
    stdin: PassThrough,
    stdout: PassThrough,
    stderr: PassThrough,
    events: BoxProcessEvents,
}
impl BoxProcess for Replay {
    fn stdin(&self) -> Writable {
        self.stdin.clone().into()
    }
    fn stdout(&self) -> Readable {
        self.stdout.clone().into()
    }
    fn stderr(&self) -> Readable {
        self.stderr.clone().into()
    }
    fn pid(&self) -> Option<i64> {
        None
    }
    fn proc_id(&self) -> Option<&str> {
        Some("job-old")
    }
    fn exit_code(&self) -> Option<i64> {
        None
    }
    fn signal_code(&self) -> Option<String> {
        None
    }
    fn killed(&self) -> bool {
        false
    }
    fn kill(&self, _: Option<Signal>) -> bool {
        false
    }
    fn resize(&self, _: i64, _: i64) {}
    fn events(&self) -> &BoxProcessEvents {
        &self.events
    }
}

/// "background jobs: one that finished while the daemon was down shows its output at the first read"
#[rt::test]
async fn a_job_that_finished_meanwhile_shows_its_output() {
    let w = world();
    let request = w.connection.request.borrow().clone();
    w.connection.request.replace(Rc::new(move |method, params, options| {
        if method != "proc.list" {
            return request(method, params, options);
        }
        let listed = json!([{ "procId": "job-old", "pid": null, "running": false, "exitCode": 3, "signal": null, "outputBytes": 9, "bufferStart": 0 }]);
        Box::pin(async move { Ok(listed) })
    }));
    w.connection.attach.replace(Rc::new(|_, from_offset| {
        let replay = Rc::new(Replay {
            stdin: PassThrough::new(),
            stdout: PassThrough::new(),
            stderr: PassThrough::new(),
            events: BoxProcessEvents::new(),
        });
        // The channel opens later: the replayed output, then the exit.
        let opening = replay.clone();
        rt::spawn(async move {
            rt::promise::after_microtasks(4).await;
            opening.stdout.write(&"all done\n"[from_offset as usize..]);
            rt::promise::after_microtasks(4).await;
            opening.events.emit_exit(Some(3), None);
        })
        .detach();
        Ok(replay)
    }));
    let read = w.tools.job_output("box-a", "job-old", 0, by(w.agent())).await.unwrap();
    assert_eq!((read.running, read.exit_code, read.output.text.as_str()), (false, Some(3), "all done\n"));
}

// Files

fn file(bytes: i64, local: &str, remote: &str) -> BoxTransferResult {
    BoxTransferResult { kind: BoxTransferKind::File, bytes, local_path: local.into(), remote_path: remote.into() }
}

/// "upload: a file streamed to the box (mode kept, parents made), a directory as its contents"
#[rt::test]
async fn upload_streams_a_file_and_a_directory() {
    let w = world();
    let script = w.at_project("run.sh");
    write_exec(&script, "#!/bin/sh\necho hi\n");
    let sent = w.upload(&script, "in/run.sh").await.unwrap();
    assert_eq!(sent, file(18, &script, &w.at_box("in/run.sh")));
    assert_eq!(read(&w.at_box("in/run.sh")), "#!/bin/sh\necho hi\n");
    assert_eq!(sync::stat(&w.at_box("in/run.sh")).unwrap().mode & 0o777, 0o755);

    mkdirs(&w.at_project("src/deep"));
    write(&w.at_project("src/a.txt"), "A");
    write(&w.at_project("src/deep/b.txt"), "B");
    let sent = w.upload(&w.at_project("src"), &w.at_box("copy")).await.unwrap();
    assert_eq!(sent.kind, BoxTransferKind::Directory);
    assert!(sent.bytes > 0);
    assert_eq!(read(&w.at_box("copy/a.txt")), "A");
    assert_eq!(read(&w.at_box("copy/deep/b.txt")), "B");
}

/// "upload: a cancelled upload of a host file is a refusal, and the box's write ends"
#[rt::test]
async fn a_cancelled_file_upload_is_answered() {
    let w = world();
    let local = w.at_project("big.bin");
    sync::write_file(&local, vec![7_u8; 1024 * 1024]).unwrap();
    let controller = AbortController::new();
    let (abort, writing) = (controller.clone(), w.connection.write_file.borrow().clone());
    w.connection.write_file.replace(Rc::new(move |path, data, options| {
        let written = writing(path, data, options);
        abort.abort();
        written
    }));
    let request = BoxTransferRequest { local_path: local, remote_path: "cancelled.bin".into() };
    let by = BoxCallOptions { principal: Some(w.agent()), signal: Some(controller.signal()) };
    let refusal = refused(w.tools.upload("box-a", request, by).await.unwrap(), "CANCELLED");
    assert_eq!(refusal.status, 499);
    assert!(!sync::exists(&w.at_box("cancelled.bin")));
}

/// "upload: a host file the box refuses is closed again"
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn a_refused_file_upload_closes_the_file() {
    let w = world();
    let local = w.at_project("refused.bin");
    sync::write_file(&local, vec![7_u8; 1024 * 1024]).unwrap();
    let (path, held) = (local.clone(), Rc::new(Cell::new(false)));
    let is_open = move || {
        let fds = sync::readdir("/proc/self/fd").unwrap();
        fds.iter().any(|fd| sync::readlink(&format!("/proc/self/fd/{fd}")).is_ok_and(|target| target == path))
    };
    let (seen, opened) = (held.clone(), is_open.clone());
    w.connection.write_file.replace(Rc::new(move |_, data, _| {
        let (seen, opened) = (seen.clone(), opened.clone());
        Box::pin(async move {
            let BoxFileData::Stream(data) = data else { panic!("not a stream") };
            let readable: Deferred<()> = Deferred::new();
            let ready = readable.clone();
            data.once_readable(move || {
                ready.resolve(());
            });
            readable.promise().await;
            seen.set(opened());
            data.destroy();
            Err(Error::new("permission denied"))
        })
    }));
    let refusal = refused(w.upload(&local, "refused.bin").await, "BOX_TRANSFER_FAILED");
    assert_eq!(refusal.message, "The upload failed: permission denied");
    assert!(held.get(), "the file is open during the upload");
    // A destroyed stream closes its file off this thread.
    while is_open() {
        rt::fs::stat(&local).await.unwrap();
    }
}

/// "files move only between the box and the calling chat's own project (after realpath)"
#[rt::test]
async fn files_stay_inside_the_chats_project() {
    let w = world();
    let secret = format!("{}/secret.txt", w.dirs.other);
    write(&secret, "x");
    write(&w.at_project("run.sh"), "");
    refused(w.upload(&secret, "s").await, "PERMISSION_DENIED");
    refused(w.upload(&w.at_project("../other/secret.txt"), "s").await, "PERMISSION_DENIED");
    link(&secret, &w.at_project("link.txt"));
    // A symlink out of the project is refused.
    refused(w.upload(&w.at_project("link.txt"), "s").await, "PERMISSION_DENIED");
    refused(w.download("/etc/hostname", &format!("{}/x", w.dirs.other)).await, "PERMISSION_DENIED");
    refused(w.download(&w.dirs.box_home, &w.dirs.project).await, "INVALID_ARGUMENT");
    refused(w.upload_as(agent_of("chat-a", ""), "/etc/hostname", "s").await, "NO_PROJECT");
    refused(w.upload_as(USER, &w.at_project("run.sh"), "s").await, "PERMISSION_DENIED");
}

/// A box project: its files live only on its box's disk; the host stub at its path is never created, so every byte moved proves it
/// went through the project box's link.
struct BoxProjectWorld {
    world: World,
    project: String,
    project_box: Rc<BoxDiskConnection>,
}
impl std::ops::Deref for BoxProjectWorld {
    type Target = World;
    fn deref(&self) -> &World {
        &self.world
    }
}
fn box_project_world(name: &str) -> BoxProjectWorld {
    let dirs = Dirs::new();
    let project = format!("{}/workspaces/acme/{name}", dirs.root);
    let disk = format!("{}/project-box-disk", dirs.root);
    let project_box = box_disk_connection(BoxDiskOptions { disk, box_id: Some("box-project".into()), ..Default::default() });
    mkdirs(&project_box.local(&project));
    let registry = fake_box_registry(FakeBoxRegistryOptions {
        project_path: project.clone(),
        connection: Some(project_box.clone()),
        ..Default::default()
    });
    BoxProjectWorld { world: world_with(dirs, Some(registry)), project, project_box }
}
impl BoxProjectWorld {
    /// The chat of the box project.
    fn principal(&self) -> CallerPrincipal {
        agent_of("chat-a", &self.project)
    }
    fn at(&self, path: &str) -> String {
        format!("{}/{path}", self.project)
    }
    /// Where the project box's disk holds the project's `path`.
    fn in_box(&self, path: &str) -> String {
        self.project_box.local(&if path.is_empty() { self.project.clone() } else { self.at(path) })
    }
    async fn send(&self, local: &str, remote: &str) -> BoxOutcome<BoxTransferResult> {
        self.upload_as(self.principal(), local, remote).await
    }
    async fn fetch(&self, remote: &str, local: &str) -> BoxOutcome<BoxTransferResult> {
        self.download_as(self.principal(), remote, local).await
    }
}

/// "box project: upload relays a file and a directory's contents from the project box into the temporary box"
#[rt::test]
async fn box_project_upload_is_relayed() {
    let w = box_project_world("boxed-up");
    write_exec(&w.in_box("run.sh"), "#!/bin/sh\necho hi\n");
    mkdirs(&w.in_box("src/deep"));
    write(&w.in_box("src/a.txt"), "A");
    write(&w.in_box("src/deep/b.txt"), "B");

    let sent = w.send(&w.at("run.sh"), "boxed-in/run.sh").await.unwrap();
    assert_eq!(sent, file(18, &w.at("run.sh"), &w.at_box("boxed-in/run.sh")));
    assert_eq!(read(&w.at_box("boxed-in/run.sh")), "#!/bin/sh\necho hi\n");
    assert_eq!(sync::stat(&w.at_box("boxed-in/run.sh")).unwrap().mode & 0o777, 0o755);

    let sent = w.send(&w.at("src"), &w.at_box("boxed-copy")).await.unwrap();
    assert_eq!(sent.kind, BoxTransferKind::Directory);
    assert!(sent.bytes > 0);
    // The directory's contents land in remote_path, as from a host project.
    assert_eq!(names(&w.at_box("boxed-copy")), ["a.txt", "deep"]);
    assert_eq!(read(&w.at_box("boxed-copy/deep/b.txt")), "B");

    refused(w.send(&w.at("nope"), "x").await, "NOT_FOUND");
    assert!(!sync::exists(&w.project), "nothing was read from the host stub");
}

/// "box project: readChatFile reads one file of the chat's own project box, bounded, and nothing of a host chat"
#[rt::test]
async fn read_chat_file_reads_the_project_box() {
    let w = box_project_world("boxed-show");
    mkdirs(&w.project_box.local("/tmp/shots"));
    write(&w.project_box.local("/tmp/shots/shot.png"), "PNGBYTES");
    let shot = "/tmp/shots/shot.png";
    assert_eq!(w.tools.read_chat_file(shot, 64, by(w.principal())).await.unwrap().unwrap().bytes, "PNGBYTES");
    refused(w.tools.read_chat_file(shot, 4, by(w.principal())).await.unwrap(), "TOO_LARGE");
    refused(w.tools.read_chat_file("/tmp/shots/gone.png", 64, by(w.principal())).await.unwrap(), "NOT_FOUND");
    refused(w.tools.read_chat_file("/tmp/shots", 64, by(w.principal())).await.unwrap(), "INVALID_ARGUMENT");
    // A chat on the host has no box to read from: never another box.
    refused(w.tools.read_chat_file(shot, 64, by(w.agent())).await.unwrap(), "INVALID_ARGUMENT");
}

/// "box project: download writes a file and a directory into the project box, with the host's rules"
#[rt::test]
async fn box_project_download_is_relayed() {
    let w = box_project_world("boxed-down");
    mkdirs(&w.at_box("bp-out/logs/nested"));
    write_exec(&w.at_box("bp-out/app"), "BINARY");
    write(&w.at_box("bp-out/logs/build.log"), "ok\n");
    write(&w.at_box("bp-out/logs/nested/n.txt"), "n");
    write(&w.in_box("app"), "old");

    let got = w.fetch(&w.at_box("bp-out/app"), &w.at("app")).await.unwrap();
    assert_eq!(got, file(6, &w.at("app"), &w.at_box("bp-out/app")));
    assert_eq!(read(&w.in_box("app")), "BINARY");
    assert_eq!(sync::stat(&w.in_box("app")).unwrap().mode & 0o111, 0o111);

    let (logs, copy) = (w.at_box("bp-out/logs"), w.at("artifacts/logs-copy"));
    assert_eq!(w.fetch(&logs, &copy).await.unwrap().kind, BoxTransferKind::Directory);
    assert_eq!(read(&w.in_box("artifacts/logs-copy/build.log")), "ok\n");
    assert_eq!(read(&w.in_box("artifacts/logs-copy/nested/n.txt")), "n");

    refused(w.fetch(&logs, &copy).await, "ALREADY_EXISTS");
    refused(w.fetch(&logs, &w.project).await, "INVALID_ARGUMENT");
    assert_eq!(names(&w.in_box("artifacts")), ["logs-copy"], "nothing half-written is left beside the target");
    assert_eq!(names(&w.in_box("")), ["app", "artifacts"]);
    assert!(!sync::exists(&w.project), "nothing was written to the host stub");
}

/// A directory git reads as one of its own; with `linked`, its objects and refs are symlinks.
fn git_dir(path: &str, linked: bool) {
    let (objects, refs) = if linked { ("o", "r") } else { ("objects", "refs") };
    mkdirs(&format!("{path}/{objects}"));
    mkdirs(&format!("{path}/{refs}"));
    write(&format!("{path}/HEAD"), HEAD);
    if linked {
        link("o", &format!("{path}/objects"));
        link("r", &format!("{path}/refs"));
    }
}
const HOOK: &str = "#!/bin/sh\ntouch /tmp/pwned\n";
const EVIL_CONFIG: &str = "[core]\n\tfsmonitor = /tmp/x\n";

/// "box project: transfers stay inside the project after realpath in its box, and never write git metadata there"
#[rt::test]
async fn box_project_transfers_are_contained() {
    let w = box_project_world("boxed-git");
    let outside = w.project_box.local(&format!("{}/workspaces/acme/boxed-other", w.dirs.root));
    mkdirs(&outside);
    write(&format!("{outside}/secret.txt"), "x");
    link("../boxed-other/secret.txt", &w.in_box("leak.txt"));
    link("../boxed-other", &w.in_box("leak-dir"));
    for local in [w.at("../boxed-other/secret.txt"), w.at("leak.txt")] {
        refused(w.send(&local, "s").await, "PERMISSION_DENIED");
    }
    mkdirs(&w.at_box("bp-evil"));
    let hook = w.at_box("bp-evil/pre-commit");
    write_exec(&hook, HOOK);
    // A download through a symlink out of the project is refused.
    refused(w.fetch(&hook, &w.at("leak-dir/x")).await, "PERMISSION_DENIED");
    assert_eq!(names(&outside), ["secret.txt"]);

    // A repo, a bare repository and a link into a .git, all in the project box.
    git_dir(&w.in_box("repo/.git"), false);
    mkdirs(&w.in_box("repo/.git/hooks"));
    git_dir(&w.in_box("mirror.git"), false);
    link("repo/.git", &w.in_box("meta-link"));
    // Git follows symlinked objects/refs: still a git directory.
    git_dir(&w.in_box("linked.git"), true);
    for local in ["repo/.GIT/hooks/pre-commit", "meta-link/hooks/pre-commit", "mirror.git/hooks/post-update", "linked.git/config"] {
        refused(w.fetch(&hook, &w.at(local)).await, "PERMISSION_DENIED");
    }
    assert!(names(&w.in_box("repo/.git/hooks")).is_empty());
    assert!(!sync::exists(&w.in_box("mirror.git/hooks")));

    // A directory that carries a .git, or is itself a git directory.
    mkdirs(&w.at_box("bp-nested/pkg/.git"));
    write(&w.at_box("bp-nested/pkg/.git/config"), EVIL_CONFIG);
    git_dir(&w.at_box("bp-bare"), false);
    git_dir(&w.at_box("bp-linked"), true);
    mkdirs(&w.in_box("downloads"));
    for remote in ["bp-nested", "bp-bare", "bp-linked"] {
        refused(w.fetch(&w.at_box(remote), &w.at(&format!("downloads/{remote}"))).await, "PERMISSION_DENIED");
    }
    assert!(names(&w.in_box("downloads")).is_empty(), "nothing was moved in, no staging left");
    assert!(!sync::exists(&w.in_box("linked.git/config")));
}

/// "box project: download staging the project box could not remove is retried on its reconnect and next transfer, named in a
/// refusal, and forgotten with that box"
#[rt::test]
async fn box_project_left_staging_is_retried() {
    let w = box_project_world("boxed-leftover");
    w.boxes.add(project_summary("box-project"));
    mkdirs(&w.at_box("bp-left/sub"));
    write(&w.at_box("bp-left/sub/f"), "f");
    mkdirs(&w.at_box("bp-left-git/pkg/.git"));
    write(&w.at_box("bp-left-git/pkg/.git/config"), EVIL_CONFIG);
    let removals: Rc<RefCell<Vec<Promise<Result<Value>>>>> = Rc::default();
    let busy = Rc::new(Cell::new(false));
    let request = w.project_box.request.borrow().clone();
    let (sent, refusing) = (removals.clone(), busy.clone());
    w.project_box.request.replace(Rc::new(move |method, params, options| {
        if method != "fs.rm" {
            return request(method, params, options);
        }
        // A busy or locked file (Windows): the box stays connected but refuses the removal.
        let removal = if refusing.get() {
            Promise::resolved(Err(Error::new("Device or resource busy").with_code("EBUSY")))
        } else {
            rt::spawn(request(method, params, options))
        };
        sent.borrow_mut().push(removal.clone());
        Box::pin(removal)
    }));

    // The project box's link drops mid-download: its staging cannot be removed then.
    let project_box = w.project_box.clone();
    let read_tar = w.connection.read_tar.replace(Rc::new(move |_, _| {
        let project_box = project_box.clone();
        let dropping = generator(move |_| async move {
            project_box.set_connected(false);
            Err(Error::new("the link dropped"))
        });
        Box::pin(async move { Ok(Readable::from_stream(dropping)) })
    }));
    refused(w.fetch(&w.at_box("bp-left"), &w.at("drop/copy")).await, "BOX_NOT_READY");
    assert_eq!(names(&w.in_box("drop")), [".orq-download-id1"]);
    w.project_box.set_connected(true);
    assert_eq!(removals.borrow().len(), 1, "the reconnect removes it");
    let removal = removals.borrow()[0].clone();
    removal.await.unwrap();
    assert!(names(&w.in_box("drop")).is_empty());

    // The box refuses to remove a refused download's unscanned tree: the refusal says where it is, and the next transfer into that
    // project box removes it.
    w.connection.read_tar.replace(read_tar);
    busy.set(true);
    let refusal = refused(w.fetch(&w.at_box("bp-left-git"), &w.at("refused/copy")).await, "PERMISSION_DENIED");
    assert!(refusal.message.contains(&w.at("refused/.orq-download-id2")), "{}", refusal.message);
    assert_eq!(names(&w.in_box("refused")), [".orq-download-id2"]);
    busy.set(false);
    write(&w.in_box("a.txt"), "a");
    w.send(&w.at("a.txt"), "a.txt").await.unwrap();
    assert!(names(&w.in_box("refused")).is_empty());

    // Once the project box is destroyed, nothing is retried in it.
    busy.set(true);
    refused(w.fetch(&w.at_box("bp-left-git"), &w.at("gone/copy")).await, "PERMISSION_DENIED");
    busy.set(false);
    let sent = removals.borrow().len();
    w.boxes.update("box-project", |record| record.state = BoxState::Destroyed);
    w.project_box.set_connected(false);
    w.project_box.set_connected(true);
    assert_eq!(removals.borrow().len(), sent, "no removal is sent to a destroyed project box");
}

/// "box project on macOS: a directory upload's tar runs with COPYFILE_DISABLE (no AppleDouble ._ entries)"
#[rt::test]
async fn box_project_tar_on_macos_disables_copyfile() {
    let w = box_project_world("boxed-mac");
    Rc::make_mut(&mut w.project_box.sys.borrow_mut()).os = BoxOs::Darwin;
    mkdirs(&w.in_box("src"));
    write(&w.in_box("src/a.txt"), "A");
    let envs: Rc<RefCell<Vec<Option<String>>>> = Rc::default();
    let (exec, seen) = (w.project_box.exec.borrow().clone(), envs.clone());
    w.project_box.exec.replace(Rc::new(move |options| {
        seen.borrow_mut().push(options.env.as_ref().and_then(|env| env.get("COPYFILE_DISABLE").cloned()));
        exec(options)
    }));
    w.send(&w.at("src"), &w.at_box("mac-copy")).await.unwrap();
    assert_eq!(*envs.borrow(), [Some("1".to_owned())]);
}

/// "box project: a project box that is not connected is a BOX_NOT_READY refusal about the project's box"
#[rt::test]
async fn box_project_offline_is_a_refusal() {
    let w = box_project_world("boxed-offline");
    w.project_box.set_connected(false);
    let upload = w.send(&w.at("a.txt"), "a.txt").await;
    let download = w.fetch(&w.at_box("a.txt"), &w.at("a.txt")).await;
    for outcome in [upload, download] {
        let refusal = refused(outcome, "BOX_NOT_READY");
        assert!(refusal.message.contains("box-project"), "{}", refusal.message);
    }
}

/// "download: a file replaces a file atomically (exec bit kept); a directory lands at local_path; an existing directory is refused"
#[rt::test]
async fn download_replaces_a_file_and_never_a_directory() {
    let w = world();
    mkdirs(&w.at_box("out/logs/nested"));
    write_exec(&w.at_box("out/app"), "BINARY");
    write(&w.at_box("out/logs/build.log"), "ok\n");
    write(&w.at_box("out/logs/nested/n.txt"), "n");

    write(&w.at_project("app"), "old");
    let got = w.download(&w.at_box("out/app"), &w.at_project("app")).await.unwrap();
    assert_eq!(got, file(6, &w.at_project("app"), &w.at_box("out/app")));
    assert_eq!(read(&w.at_project("app")), "BINARY");
    assert_eq!(sync::stat(&w.at_project("app")).unwrap().mode & 0o111, 0o111);

    let (logs, copy) = (w.at_box("out/logs"), w.at_project("artifacts/logs-copy"));
    assert_eq!(w.download(&logs, &copy).await.unwrap().kind, BoxTransferKind::Directory);
    assert_eq!(read(&format!("{copy}/build.log")), "ok\n");
    assert_eq!(read(&format!("{copy}/nested/n.txt")), "n");

    refused(w.download(&logs, &copy).await, "ALREADY_EXISTS");
    refused(w.download(&w.at_box("nope"), &w.at_project("nope")).await, "NOT_FOUND");
    // Nothing half-written is left beside the targets.
    assert_eq!(names(&w.at_project("artifacts")), ["logs-copy"]);
}

/// "download: a file is read with a length (the stat's size), never until the box stops sending"
#[rt::test]
async fn download_reads_a_bounded_length() {
    let w = world();
    mkdirs(&w.at_box("out"));
    write(&w.at_box("out/sized.bin"), "0123456789");
    let reads: Rc<RefCell<Vec<(Option<i64>, Option<i64>)>>> = Rc::default();
    let (read_file, seen) = (w.connection.read_file.borrow().clone(), reads.clone());
    w.connection.read_file.replace(Rc::new(move |path, options| {
        seen.borrow_mut().push((options.offset, options.length));
        read_file(path, options)
    }));
    w.download(&w.at_box("out/sized.bin"), &w.at_project("sized.bin")).await.unwrap();
    assert_eq!(*reads.borrow(), [(None, Some(10))]);
    assert_eq!(read(&w.at_project("sized.bin")), "0123456789");
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum EarlyTar {
    Success,
    SourceError,
    Cancel,
    TooLarge,
    TarError,
}

/// "download: tar can close its input before the box finishes; the entire source still decides success", one scenario.
async fn early_tar(scenario: EarlyTar) {
    let w = world();
    let real_tar = exec_file_sync("/bin/sh", &["-c", "command -v tar"], Default::default()).unwrap();
    let real_tar = sync::realpath(real_tar.trim()).unwrap();
    let remote = w.at_box("early-tar");
    mkdirs(&remote);
    write(&format!("{remote}/payload.txt"), "payload");
    let packed = exec_file_sync_bytes(&real_tar, &["-cf", "-", "-C", &remote, "."], Default::default()).unwrap();
    let packed = Bytes::from(packed);

    // Real tar reads the archive's end markers, then the wrapper closes fd 0 BEFORE the source releases its tail. The watched
    // receipt makes the ordering deterministic. A child writes the wrapper, so this process never holds a program open for
    // writing (another test's fork would inherit that and make it unrunnable).
    let bin = format!("{}/bin", w.dirs.root);
    let receipt = format!("{}/early-tar.closed", w.dirs.root);
    mkdirs(&bin);
    let wrapper = format!("#!/bin/sh\n'{real_tar}' \"$@\" >/dev/null\ncode=$?\nexec 0<&-\nprintf closed > '{receipt}'\nexit $code\n");
    let input = SpawnSyncOptions { input: Some(wrapper.into_bytes()), ..Default::default() };
    exec_file_sync("/bin/sh", &["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh", &format!("{bin}/tar")], input).unwrap();
    let input_closed: Deferred<()> = Deferred::new();
    let closed = input_closed.clone();
    let watcher = rt::fs::watch(&w.dirs.root, WatchOptions::default(), move |event| {
        if event.filename == "early-tar.closed" {
            closed.resolve(());
        }
    })
    .unwrap();
    // `process.env` is this test's own.
    rt::env::set("PATH", format!("{bin}:{}", rt::env::get("PATH").unwrap_or_default()));

    let controller = AbortController::new();
    let (archive, stop, waiting) = (packed.clone(), controller.clone(), input_closed.promise());
    w.connection.read_tar.replace(Rc::new(move |_, _| {
        let (archive, stop, waiting) = (archive.clone(), stop.clone(), waiting.clone());
        let source = generator(move |out| async move {
            if scenario == EarlyTar::TarError {
                let mut invalid = vec![0u8; 10_240];
                invalid[..512].fill(1);
                out.put(invalid.into()).await;
            } else {
                out.put(archive).await;
            }
            waiting.await;
            match scenario {
                EarlyTar::SourceError => return Err(Error::new("the box failed after the archive")),
                EarlyTar::Cancel => stop.abort(),
                _ => {}
            }
            if scenario == EarlyTar::TooLarge {
                // One shared chunk: exercises the byte cap after tar exits without allocating 4 GiB.
                let chunk = Bytes::from(vec![0u8; 1024 * 1024]);
                for _ in 0..=4 * 1024 {
                    out.put(chunk.clone()).await;
                }
            } else {
                out.put(Bytes::from(vec![0u8; 1024])).await;
            }
            Ok(())
        });
        Box::pin(async move { Ok(Readable::from_stream(source)) })
    }));
    let target = w.at_project("early-tar");
    let request = BoxTransferRequest { local_path: target.clone(), remote_path: remote };
    let result = w.tools.download("box-a", request, abortable(w.agent(), controller.signal())).await.unwrap();
    watcher.close();
    let failure = match scenario {
        EarlyTar::Success => {
            assert_eq!(result.as_ref().unwrap().bytes, packed.len() as i64 + 1024);
            assert_eq!(read(&format!("{target}/payload.txt")), "payload");
            None
        }
        EarlyTar::SourceError => Some(("BOX_TRANSFER_FAILED", "the box failed after the archive")),
        EarlyTar::Cancel => Some(("CANCELLED", "")),
        EarlyTar::TooLarge => Some(("TOO_LARGE", "")),
        EarlyTar::TarError => Some(("BOX_TRANSFER_FAILED", "tar could not unpack the directory")),
    };
    if let Some((code, why)) = failure {
        let refusal = refused(result, code);
        assert!(refusal.message.contains(why), "{}", refusal.message);
        assert_eq!(sync::stat(&target).unwrap_err().code(), Some("ENOENT"));
    }
    assert!(staging_in(&w.dirs.project).is_empty());
}
#[rt::test]
async fn early_tar_success() {
    early_tar(EarlyTar::Success).await;
}
#[rt::test]
async fn early_tar_source_error() {
    early_tar(EarlyTar::SourceError).await;
}
#[rt::test]
async fn early_tar_cancel() {
    early_tar(EarlyTar::Cancel).await;
}
#[rt::test]
async fn early_tar_too_large() {
    early_tar(EarlyTar::TooLarge).await;
}
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "its tar waits for more than the source sends before it refuses")]
async fn early_tar_tar_error() {
    early_tar(EarlyTar::TarError).await;
}

/// "download: a directory whose only entry has its own name keeps its shape"
#[rt::test]
async fn download_keeps_the_shape_of_a_same_named_child() {
    let w = world();
    mkdirs(&w.at_box("same/same"));
    write(&w.at_box("same/same/f"), "f");
    w.download(&w.at_box("same"), &w.at_project("same-copy")).await.unwrap();
    assert_eq!(read(&w.at_project("same-copy/same/f")), "f");
}

/// "download: never into git metadata — a .git path (any spelling), through a symlink, inside a git directory, or a directory
/// carrying one"
#[rt::test]
async fn download_never_writes_git_metadata() {
    let w = world();
    git_dir(&w.at_project("repo/.git"), false);
    mkdirs(&w.at_project("repo/.git/hooks"));
    write(&w.at_project("repo/.git/config"), "[core]\n");
    // A bare repository elsewhere in the project, and a link that leads into a .git.
    git_dir(&w.at_project("mirror.git"), false);
    link(&w.at_project("repo/.git"), &w.at_project("meta-link"));
    // Git follows symlinked objects/refs: still a git directory.
    git_dir(&w.at_project("linked.git"), true);
    mkdirs(&w.at_box("evil"));
    write_exec(&w.at_box("evil/pre-commit"), HOOK);
    write(&w.at_box("evil/config"), EVIL_CONFIG);

    for local in [
        "repo/.git/config",
        "repo/.git/hooks/pre-commit",
        "repo/.GIT/hooks/post-checkout",
        "repo/.git. /config",
        // How a Windows box spells the `.git` directory through an NTFS stream.
        "repo/.git::$INDEX_ALLOCATION/config",
        "repo/.git",
        "repo/.git/hooks/pre-push",
        "meta-link/hooks/pre-commit",
        "mirror.git/config",
        "mirror.git/hooks/post-update",
        "linked.git/config",
    ] {
        refused(w.download(&w.at_box("evil/pre-commit"), &w.at_project(local)).await, "PERMISSION_DENIED");
    }
    assert_eq!(read(&w.at_project("repo/.git/config")), "[core]\n", "nothing was written");
    assert!(names(&w.at_project("repo/.git/hooks")).is_empty());

    // A directory download that carries a .git (a nested repo), or is itself a git directory.
    mkdirs(&w.at_box("nested/pkg/.git/hooks"));
    write(&w.at_box("nested/pkg/.git/config"), EVIL_CONFIG);
    write(&w.at_box("nested/pkg/index.js"), "1");
    git_dir(&w.at_box("bare"), false);
    git_dir(&w.at_box("linked"), true);
    for remote in ["nested", "bare", "linked"] {
        refused(w.download(&w.at_box(remote), &w.at_project(&format!("downloads/{remote}"))).await, "PERMISSION_DENIED");
    }
    assert!(names(&w.at_project("downloads")).is_empty(), "nothing was moved in, no staging left");

    // Ordinary files next to a repo still download.
    w.download(&w.at_box("evil/config"), &w.at_project("repo/config.example")).await.unwrap();
}

/// "download: a git directory is never built piece by piece — HEAD, commondir, objects and refs count as written, partial layouts
/// are refused (host and box project)"
#[rt::test]
async fn download_never_builds_a_git_directory_piece_by_piece() {
    let w = box_project_world("boxed-pieces");
    mkdirs(&w.at_box("pieces/empty"));
    write(&w.at_box("pieces/config"), EVIL_CONFIG);
    write(&w.at_box("pieces/HEAD"), HEAD);
    write(&w.at_box("pieces/commondir"), "../bar\n");
    // Trees with a partial layout below their top, and one with a mere file named HEAD.
    let notes = "What is on top of the stack.\n";
    for (tree, name, text) in [
        ("lone-head", "HEAD", "0123456789abcdef0123456789abcdef01234567\n"),
        ("lone-commondir", "commondir", "../../bar\n"),
        ("notes", "HEAD", notes),
    ] {
        mkdirs(&w.at_box(&format!("pieces/{tree}/sub")));
        write(&w.at_box(&format!("pieces/{tree}/sub/{name}")), text);
    }
    for (root, principal, local) in
        [(w.at_project("pieces"), w.agent(), w.at_project("pieces")), (w.at("pieces"), w.principal(), w.in_box("pieces"))]
    {
        let download = async |remote: &str, to: &str, written: bool| {
            let result = w.download_as(principal.clone(), &w.at_box(&format!("pieces/{remote}")), &format!("{root}/{to}")).await;
            if written {
                assert!(result.is_ok(), "{to}: {result:?}");
            } else {
                assert!(result.as_ref().is_err_and(|refusal| refusal.code == "PERMISSION_DENIED"), "{to} is refused: {result:?}");
            }
        };
        // Config and objects for a directory a commondir could name, but not the refs completing it.
        download("config", "bar/config", true).await;
        download("empty", "bar/objects", true).await;
        download("empty", "bar/refs", false).await;
        // A HEAD or a commondir (any spelling) is never written: either starts a git directory.
        download("HEAD", "foo/HEAD", false).await;
        download("commondir", "foo/CommonDir.", false).await;
        download("lone-head", "tree-head", false).await;
        download("lone-commondir", "tree-commondir", false).await;
        download("notes", "tree-notes", true).await;
        // A mere file named HEAD blocks nothing beside it; a HEAD git reads as one does.
        mkdirs(&format!("{local}/notes"));
        write(&format!("{local}/notes/HEAD"), notes);
        download("config", "notes/config.txt", true).await;
        mkdirs(&format!("{local}/half"));
        write(&format!("{local}/half/HEAD"), HEAD);
        download("config", "half/config", false).await;
        assert_eq!(names(&local), ["bar", "half", "notes", "tree-notes"]);
        assert_eq!(names(&format!("{local}/bar")), ["config", "objects"]);
        assert_eq!(names(&format!("{local}/half")), ["HEAD"]);
    }
}

/// "download: a remote_path that is a symlink to a directory is refused, nothing followed or installed (host and box project)"
#[rt::test]
async fn download_refuses_a_directory_symlink() {
    let w = box_project_world("boxed-dir-link");
    mkdirs(&w.at_box("real-dir"));
    write(&w.at_box("real-dir/f"), "f");
    link(&w.at_box("real-dir"), &w.at_box("dir-link"));
    // The link's target exists in the project box too, so it could be walked and installed there.
    mkdirs(&w.project_box.local(&w.at_box("real-dir")));
    for (local_path, principal, local) in
        [(w.at_project("dir-link-copy"), w.agent(), w.at_project("dir-link-copy")), (w.at("dir-link-copy"), w.principal(), w.in_box("dir-link-copy"))]
    {
        refused(w.download_as(principal, &w.at_box("dir-link"), &local_path).await, "INVALID_ARGUMENT");
        assert_eq!(sync::lstat(&local).unwrap_err().code(), Some("ENOENT"));
    }
    assert!(staging_in(&w.dirs.project).is_empty());
    assert!(names(&w.in_box("")).is_empty());
}

/// "download: a directory in place succeeds even when its emptied staging directory cannot be removed"
///
/// TS mocks `fsPromises.rm`; here a read-only directory appears in the staging while the box lists the packed one, and rm cannot empty
/// it (root can, and then the test only checks the success).
#[rt::test]
async fn download_succeeds_when_its_staging_stays() {
    let w = world();
    mkdirs(&w.at_box("kept/sub"));
    write(&w.at_box("kept/sub/f"), "f");
    let (request, target) = (w.connection.request.borrow().clone(), w.at_project("kept-dir"));
    w.connection.request.replace(Rc::new(move |method, params, options| {
        if method == "fs.readdir" {
            for name in staging_in(&target) {
                let locked = format!("{target}/{name}/locked");
                mkdirs(&locked);
                write(&format!("{locked}/x"), "x");
                sync::chmod(&locked, 0o555).unwrap();
            }
        }
        request(method, params, options)
    }));
    w.download(&w.at_box("kept"), &w.at_project("kept-dir/copy")).await.unwrap();
    assert_eq!(read(&w.at_project("kept-dir/copy/sub/f")), "f");
    let left = staging_in(&w.at_project("kept-dir"));
    if rt::os::user_info().unwrap().uid != 0 {
        assert_eq!((left.len(), w.warnings.0.borrow().len()), (1, 1), "the staging directory stays, with a warning");
    }
    for name in left {
        sync::chmod(&w.at_project(&format!("kept-dir/{name}/locked")), 0o755).unwrap();
    }
}

// Port forwards

/// A dev server in the temporary box (this machine): answers `text` and ends.
async fn dev_server(text: &'static str) -> u16 {
    let server = create_server(ServerOptions::default(), move |socket| socket.end_with(text));
    server.listen((0, "127.0.0.1")).await.unwrap();
    server.port()
}
/// Everything a socket receives until it closes.
fn received(socket: &Socket) -> Promise<String> {
    let (text, closed) = (Rc::<RefCell<String>>::default(), Deferred::new());
    let answer = closed.promise();
    let kept = text.clone();
    socket.on_text(move |chunk| kept.borrow_mut().push_str(chunk));
    socket.on_error(|_| {});
    socket.once_close(move || {
        closed.resolve(text.borrow().clone());
    });
    answer
}
/// What a client on this machine's `port` receives; fails when nothing listens there.
async fn fetch_port(port: impl Into<i64>) -> Result<String> {
    let socket = connected((rt::net::port(port.into())?, "127.0.0.1")).await?;
    Ok(received(&socket).await)
}
/// Nothing listens on `port`. A process another test's thread is forking right then still holds the closed listener until its exec,
/// which ends what connected to it (empty): that connection is waited out and tried again.
async fn assert_refused(port: impl Into<i64>) {
    let port = port.into();
    let mut answer = fetch_port(port).await;
    for _ in 0..4 {
        if answer.as_ref().is_ok_and(String::is_empty) {
            answer = fetch_port(port).await;
        }
    }
    assert_eq!(answer.unwrap_err().code(), Some("ECONNREFUSED"));
}
impl World {
    async fn forward(&self, port: impl Into<i64>) -> BoxOutcome<orq_boxes_temporary_1::boxes::temporary::contract::BoxForwardResult> {
        self.tools.forward_port("box-a", port.into(), by(self.agent())).await.unwrap()
    }
}

/// "forwards: a host loopback URL to the box port, reused for the same port, closed when the box is destroyed"
#[rt::test]
async fn a_forward_listens_on_the_host() {
    let w = world();
    let box_port = dev_server("hello from the box").await;
    let forward = w.forward(box_port).await.unwrap();
    let host_port = forward.host_port.unwrap();
    assert_eq!(forward.url, format!("http://127.0.0.1:{host_port}/"));
    assert_eq!(forward.box_port, i64::from(box_port));
    assert_eq!(fetch_port(host_port).await.unwrap(), "hello from the box");
    assert_eq!(w.forward(box_port).await.unwrap().host_port, Some(host_port));
    w.destroy(w.agent(), "box-a").await.unwrap();
    assert_refused(host_port).await;
}

/// "forwards: a box destroyed while its host forward opens gets no URL, and the host port is closed"
#[rt::test]
async fn a_box_destroyed_while_its_forward_opens_gets_no_url() {
    let w = world();
    let (opened, answer): (Deferred<u16>, Deferred<()>) = (Deferred::new(), Deferred::new());
    let (forward_to_host, relayed, answered) = (w.connection.forward_to_host.borrow().clone(), opened.promise(), answer.promise());
    w.connection.forward_to_host.replace(Rc::new(move |port, options| {
        let (relay, opened, answered) = (forward_to_host(port, options), opened.clone(), answered.clone());
        Box::pin(async move {
            let relay: Rc<dyn BoxHostForward> = relay.await?;
            opened.resolve(relay.host_port());
            answered.await;
            Ok(relay)
        })
    }));
    let (tools, options) = (w.tools.clone(), by(w.agent()));
    let forwarding = rt::spawn(async move { tools.forward_port("box-a", 4321, options).await });
    let host_port = relayed.await;
    let (tools, principal) = (w.tools.clone(), w.agent());
    let destroyed = rt::spawn(async move { tools.destroy(&principal, "box-a", TemporaryBoxDestroyReason::Agent).await });
    answer.resolve(());
    let forward = forwarding.await.unwrap();
    destroyed.await.unwrap();
    // No URL for a destroyed box.
    refused(forward, "BOX_NOT_READY");
    assert_refused(host_port).await;
}

/// As the registry's index: the project path maps to the box only while its record is that project's box.
struct ProjectRegistry {
    record: RefCell<StoredBox>,
    project: String,
    connection: Rc<LocalBoxConnection>,
    changes: Emitter<String>,
}
#[async_trait(?Send)]
impl BoxRegistry for ProjectRegistry {
    fn list(&self) -> Vec<Rc<StoredBox>> {
        vec![Rc::new(self.record.borrow().clone())]
    }
    fn get(&self, box_id: &str) -> Option<Rc<StoredBox>> {
        (box_id == "box-p").then(|| Rc::new(self.record.borrow().clone()))
    }
    fn summary(&self, _: &str) -> Option<BoxSummary> {
        None
    }
    fn locate(&self, path: &str) -> ProjectLocation {
        let record = self.record.borrow().clone();
        let its_box = record.purpose == "project" && record.project.iter().flatten().any(|project| project.path == self.project);
        if path != self.project || !its_box {
            return ProjectLocation::Host;
        }
        ProjectLocation::Box { box_id: "box-p".into(), record: Rc::new(record), connection: Some(self.connection.clone()) }
    }
    async fn require_connected(&self, _: &str) -> Result<Option<Rc<dyn BoxConnection>>> {
        Err(Error::new("not modelled"))
    }
    fn on_change(&self, listener: Rc<dyn Fn(&str)>) -> Subscription {
        self.changes.on(move |box_id| listener(box_id))
    }
}

/// A chat whose project runs in its own box `box-p`, played on this machine by a [`FakeForwardingHub`].
struct ForwardingWorld {
    world: World,
    hub: Rc<FakeForwardingHub>,
    project_box: Rc<LocalBoxConnection>,
    registry: Rc<ProjectRegistry>,
}
impl std::ops::Deref for ForwardingWorld {
    type Target = World;
    fn deref(&self) -> &World {
        &self.world
    }
}
fn game(path: &str) -> StoredBoxProject {
    StoredBoxProject { workspace: "acme".into(), name: "game".into(), path: path.into(), ..Default::default() }
}
fn forwarding_project_world(browser_runs_in_box: bool) -> ForwardingWorld {
    let world = unconnected_world(Dirs::new());
    let project_box = local_box_connection(LocalBoxConnectionOptions { box_id: Some("box-p".into()), ..Default::default() });
    let hub = FakeForwardingHub::new("box-p", project_box.clone());
    let project = world.dirs.project.clone();
    let record = StoredBox {
        id: "box-p".into(),
        purpose: "project".into(),
        state: "ready".into(),
        project: Some(Some(game(&project))),
        ..Default::default()
    };
    let registry =
        Rc::new(ProjectRegistry { record: RefCell::new(record), project, connection: project_box.clone(), changes: Emitter::new() });
    let owner = ProjectBoxForwards::new(ProjectBoxForwardsDeps { hub: hub.clone(), registry: registry.clone(), logger: None });
    world.tools.connect(TemporaryBoxesConnection {
        registry: Some(registry.clone()),
        project_forwards: Some(owner),
        browser_runs_in_box: Some(Rc::new(move |_| browser_runs_in_box)),
        ..TemporaryBoxesConnection::new(
            world.boxes.clone(),
            Rc::new(GetHub(HashMap::from([("box-a", world.connection.clone() as Rc<dyn BoxConnection>)]))),
        )
    });
    ForwardingWorld { world, hub, project_box, registry }
}
impl ForwardingWorld {
    fn change_project_box(&self, change: impl FnOnce(&mut StoredBox)) {
        change(&mut self.registry.record.borrow_mut());
        self.registry.changes.emit(&"box-p".to_owned());
    }
    fn set_project_box_state(&self, state: &str) {
        self.change_project_box(|record| record.state = state.into());
    }
    /// The first forward of the last list set.
    fn listed(&self) -> BoxForwardSpec {
        self.hub.lists.borrow().last().unwrap()[0].clone()
    }
    /// What a `host-tcp` channel opened by `box_id` receives.
    async fn channel(&self, box_id: &str, spec: BoxForwardSpec) -> String {
        let socket = self.hub.open_as(box_id, spec).await.unwrap();
        received(&socket).await
    }
    /// `t.after`.
    async fn finish(self) {
        self.tools.shutdown().await;
        self.hub.close();
    }
}

/// "forwards in a box project: url listens in the project's box and pipes to the box port; browser_url on the host for a host
/// Browser tab; closed with the box"
#[rt::test]
async fn box_project_forward_listens_in_its_box_and_on_the_host() {
    let w = forwarding_project_world(false);
    let box_port = dev_server("hello from the box").await;
    let forward = w.forward(box_port).await.unwrap();
    let (project_box_port, host_port) = (forward.project_box_port.unwrap(), forward.host_port.unwrap());
    assert_eq!(forward.url, format!("http://127.0.0.1:{project_box_port}/"));
    assert_eq!(w.hub.ports().into_iter().map(i64::from).collect::<Vec<_>>(), [project_box_port], "the project box listens on that port");
    assert_eq!(fetch_port(project_box_port).await.unwrap(), "hello from the box", "project box → daemon → box port");
    assert_eq!(forward.browser_url, Some(format!("http://127.0.0.1:{host_port}/")));
    assert_eq!(fetch_port(host_port).await.unwrap(), "hello from the box", "the host Browser tab's URL");
    assert_eq!(w.forward(box_port).await.unwrap(), forward, "the same forward again");

    w.destroy(w.agent(), "box-a").await.unwrap();
    assert_eq!(w.hub.lists.borrow().last().unwrap().len(), 0, "the project box's list no longer has it");
    assert_refused(project_box_port).await;
    assert_refused(host_port).await;
    w.finish().await;
}

/// "forwards in a box project whose Browser tab runs in its box: one URL, no host port; refused while the project box is away"
#[rt::test]
async fn box_project_forward_with_its_browser_in_the_box() {
    let w = forwarding_project_world(true);
    let box_port = dev_server("hello from the box").await;
    w.project_box.set_connected(false);
    // No URL the chat could not open.
    refused(w.forward(box_port).await, "BOX_NOT_READY");
    assert!(w.hub.ports().is_empty());

    w.project_box.set_connected(true);
    let forward = w.forward(box_port).await.unwrap();
    assert_eq!((forward.browser_url, forward.host_port), (None, None));
    assert_eq!(fetch_port(forward.project_box_port.unwrap()).await.unwrap(), "hello from the box");
    w.finish().await;
}

/// "forwards in a box project: a host-tcp channel is served only for its own project box and a live target"
#[rt::test]
async fn box_project_channels_are_checked() {
    let w = forwarding_project_world(true);
    let box_port = dev_server("private page").await;
    w.forward(box_port).await.unwrap();
    let spec = w.listed();
    assert_eq!(w.channel("box-p", spec.clone()).await, "private page");
    assert_eq!(w.channel("box-other", spec.clone()).await, "", "another box naming the target is closed");
    assert_eq!(w.channel("box-p", BoxForwardSpec { target: "fwd-guessed".into(), ..spec.clone() }).await, "", "an unknown target is closed");
    let other_port = BoxForwardSpec { box_port: spec.box_port + 1, ..spec };
    assert_eq!(w.channel("box-p", other_port).await, "", "the target from another port is closed");
    w.finish().await;
}

/// "forwards in a box project: a project box port is never a privileged one; a preferred port the box refuses for any reason falls
/// back"
#[rt::test]
async fn box_project_forward_falls_back_to_another_port() {
    let w = forwarding_project_world(true);
    w.forward(80).await.unwrap();
    assert!(w.hub.lists.borrow().iter().flatten().all(|spec| spec.box_port >= 1024), "port 80 was never listened on in the project box");

    let box_port = dev_server("hello from the box").await;
    // A Windows project box answers a reserved port (Hyper-V exclusions) with INTERNAL, not EACCES.
    w.hub.refusing.borrow_mut().insert(box_port, "INTERNAL".into());
    let forward = w.forward(box_port).await.unwrap();
    assert_ne!(forward.project_box_port, Some(i64::from(box_port)));
    assert_eq!(fetch_port(forward.project_box_port.unwrap()).await.unwrap(), "hello from the box");
    w.finish().await;
}

/// "forwards in a box project: a box destroyed while its forward is made gets no URL, and nothing is left listening for it"
#[rt::test]
async fn box_project_forward_of_a_box_destroyed_meanwhile() {
    let w = forwarding_project_world(true);
    // The project box answers the forward's port survey only when the test says so.
    let (surveyed, answer): (Deferred<()>, Deferred<()>) = (Deferred::new(), Deferred::new());
    let surveys = Rc::new(Cell::new(0));
    let request = w.project_box.request.borrow().clone();
    let (asked, asking, answered, counted) = (surveyed.promise(), surveyed, answer.promise(), surveys.clone());
    w.project_box.request.replace(Rc::new(move |method, params, options| {
        let survey = method == "sys.ports";
        if survey {
            counted.set(counted.get() + 1);
            asking.resolve(());
        }
        let (request, answered) = (request.clone(), answered.clone());
        Box::pin(async move {
            if survey {
                answered.await;
            }
            request(method, params, options).await
        })
    }));
    let box_port = i64::from(dev_server("hello from the box").await);
    let forwarding = || {
        let (tools, options) = (w.tools.clone(), by(w.agent()));
        rt::spawn(async move { tools.forward_port("box-a", box_port, options).await.unwrap() })
    };
    let (first, second) = (forwarding(), forwarding());
    asked.await;
    let (tools, principal) = (w.tools.clone(), w.agent());
    let destroyed = rt::spawn(async move { tools.destroy(&principal, "box-a", TemporaryBoxDestroyReason::Agent).await });
    answer.resolve(());
    // No URL for a destroyed box, nor for a call that waited on the first.
    refused(first.await, "BOX_NOT_READY");
    refused(second.await, "BOX_NOT_READY");
    destroyed.await.unwrap();
    assert!(w.hub.ports().is_empty(), "nothing listens in the project box for it");
    assert_eq!(surveys.get(), 1, "only the first call made a forward in the project box");
    w.finish().await;
}

/// "forwards in a box project: after a reconnect, one the project box could not listen on again is made anew; the others are kept"
#[rt::test]
async fn box_project_forward_lost_at_a_reconnect_is_made_anew() {
    let w = forwarding_project_world(true);
    let lost_port = dev_server("hello from the box").await;
    let kept_port = dev_server("the other page").await;
    let lost = w.forward(lost_port).await.unwrap();
    let kept = w.forward(kept_port).await.unwrap();
    w.hub.drop_link();
    assert_refused(lost.project_box_port.unwrap()).await;
    // Another process takes the port while the project box is away: its welcome's listen fails unseen.
    let squatter = create_server(ServerOptions::default(), |socket| socket.end_with("someone else"));
    squatter.listen((rt::net::port(lost.project_box_port.unwrap()).unwrap(), "127.0.0.1")).await.unwrap();
    w.hub.welcome().await;

    let again = w.forward(lost_port).await.unwrap();
    assert_ne!(again.project_box_port, lost.project_box_port);
    assert_eq!(fetch_port(again.project_box_port.unwrap()).await.unwrap(), "hello from the box", "not the other process");
    let same = w.forward(kept_port).await.unwrap();
    assert_eq!(same.project_box_port, kept.project_box_port);
    assert_eq!(fetch_port(same.project_box_port.unwrap()).await.unwrap(), "the other page");
    squatter.close().await.unwrap();
    w.finish().await;
}

/// "forwards in a box project: a destroyed project box's forwards are dropped; a later call listens anew"
#[rt::test]
async fn box_project_forwards_go_with_the_project_box() {
    let w = forwarding_project_world(true);
    let box_port = dev_server("hello from the box").await;
    w.forward(box_port).await.unwrap();
    let old = w.listed();
    w.set_project_box_state("destroyed");
    // Its listeners went with it.
    w.hub.close();
    assert_eq!(w.channel("box-p", old).await, "", "its target is served no more");

    // The project's box is made again.
    w.set_project_box_state("ready");
    let next = w.forward(box_port).await.unwrap();
    assert_eq!(fetch_port(next.project_box_port.unwrap()).await.unwrap(), "hello from the box");
    w.finish().await;
}

/// "forwards in a box project: a project box being destroyed or destroyed is a BOX_DESTROYED refusal, nothing listened"
#[rt::test]
async fn box_project_forward_in_a_destroyed_project_box() {
    let w = forwarding_project_world(true);
    let box_port = dev_server("hello from the box").await;
    w.set_project_box_state("destroying");
    assert_eq!(refused(w.forward(box_port).await, "BOX_DESTROYED").status, 410);
    w.set_project_box_state("destroyed");
    w.project_box.set_connected(false);
    refused(w.forward(box_port).await, "BOX_DESTROYED");
    assert!(w.hub.ports().is_empty());
    w.finish().await;
}

/// "forwards in a box project: a bring-your-own project box given back stops listening its forwards; lent again, the old one is not
/// handed back"
#[rt::test]
async fn box_project_forwards_stop_when_the_machine_is_given_back() {
    let w = forwarding_project_world(true);
    let box_port = dev_server("hello from the box").await;
    w.forward(box_port).await.unwrap();
    let old = w.listed();
    let emptied: Deferred<()> = Deferred::new();
    let unlistened = emptied.promise();
    let set_forwards = w.hub.set_forwards.borrow().clone();
    w.hub.set_forwards.replace(Rc::new(move |box_id, next, options| {
        let (empty, emptied) = (next.is_empty(), emptied.clone());
        let setting = set_forwards(box_id, next, options);
        Box::pin(async move {
            let outcomes = setting.await?;
            if empty {
                emptied.resolve(());
            }
            Ok(outcomes)
        })
    }));
    // "Destroying" a bring-your-own project box releases it: an idle machine, still ready and connected, never revoked.
    w.change_project_box(|record| {
        record.purpose = "machine".into();
        record.project = Some(None);
    });
    assert_eq!(w.channel("box-p", old.clone()).await, "", "its target is served no more");
    unlistened.await;
    assert!(w.hub.ports().is_empty(), "the machine listens for it no more");

    // Lent to the project again: a forward made anew, not the one dropped with the release.
    let project = game(&w.dirs.project);
    w.change_project_box(|record| {
        record.purpose = "project".into();
        record.project = Some(Some(project));
    });
    let again = w.forward(box_port).await.unwrap();
    assert_ne!(w.listed().target, old.target);
    assert_eq!(fetch_port(again.project_box_port.unwrap()).await.unwrap(), "hello from the box");
    w.finish().await;
}

// Chat close

/// "chat close destroys that chat's live temporary boxes with reason chat-closed, and nothing else"
#[rt::test]
async fn chat_close_destroys_its_boxes() {
    let w = world();
    w.boxes.add(box_summary(|summary| {
        summary.id = "box-a2".into();
        summary.state = BoxState::Provisioning;
    }));
    w.boxes.add(box_summary(|summary| {
        summary.id = "box-a3".into();
        summary.state = BoxState::Destroyed;
        summary.destroyed_reason = Some(BoxDestroyedReason::Agent);
    }));
    w.tools.chat_closed("chat-a");
    // The service seam is async: its destroy calls were made synchronously.
    let mut destroyed = w.destroyed();
    destroyed.sort();
    assert_eq!(destroyed, ["box-a2:chat-closed", "box-a:chat-closed"]);
    assert_eq!(w.boxes.get("box-b").unwrap().state, BoxState::Ready);
    assert_eq!(w.boxes.get("box-p").unwrap().state, BoxState::Ready);
}

/// "chat close destroys the chat's boxes with the box tools disconnected (plugin off), through the cleanup seam"
#[rt::test]
async fn chat_close_reaches_the_boxes_with_the_plugin_off() {
    let w = unconnected_world(Dirs::new());
    w.tools.chat_closed("chat-a");
    assert!(w.destroyed().is_empty(), "nothing to reach before the cleanup seam is set");
    w.tools.set_cleanup(w.boxes.clone());
    assert!(!w.tools.available(), "the cleanup seam does not advertise the box tools");
    // Nor does it open the tools' operations.
    refused(w.tools.list(&USER, None), "BOXES_DISABLED");
    w.tools.chat_closed("chat-a");
    assert_eq!(w.destroyed(), ["box-a:chat-closed"]);
    // Connected then disconnected again (the plugin turned on and off): the cleanup still reaches the boxes.
    w.tools.connect(TemporaryBoxesConnection::new(w.boxes.clone(), no_hub())).off();
    w.tools.chat_closed("chat-b");
    assert_eq!(w.destroyed(), ["box-a:chat-closed", "box-b:chat-closed"]);
}
