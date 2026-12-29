//! Port of apps/daemon/src/boxes/remote/exec/sandbox.test.ts
use super::*;
use crate::boxes::remote::exec::run::run_test::short_process;
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, LocalBoxConnection, LocalBoxConnectionOptions, local_box_connection};
use orq_boxes_remote_1::boxes::remote::exec::testing::{
    FakeAgentConnection, FakeAgentConnectionOptions, FakeBoxes, FakeProcHandlers, FakeProcStream, box_record, fake_agent_connection, fake_boxes,
};
use orq_config_3::config_pkg::StoredBoxProject;
use orq_workflows_1::workflows::contracts::SandboxResult;
use rt::abort::{AbortController, AbortSignal};
use rt::date::Date;
use rt::testing::{TempDir, temp_dir};

/// The attempts' root and the box project under it.
struct Dirs {
    root: TempDir,
    project: String,
}
impl Dirs {
    async fn new() -> Self {
        let root = temp_dir("orq-box-sandbox-");
        let project = root.join("ws/app");
        fs::mkdir(&project, MkdirOptions::RECURSIVE).await.unwrap();
        Self { root, project }
    }
    async fn fresh(&self) -> String {
        let dir = self.root.join(&format!("attempts/attempt-{}", crypto::random_uuid()));
        fs::mkdir(&dir, MkdirOptions::RECURSIVE).await.unwrap();
        dir
    }
    async fn request(&self, kind: SandboxKind, source: &str) -> SandboxSpawnRequest {
        SandboxSpawnRequest {
            kind,
            source: source.into(),
            shell: None,
            cwd: self.project.clone(),
            env: IndexMap::new(),
            input: None,
            memory_mb: None,
            timeout_ms: 30_000.0,
            attempt_dir: self.fresh().await,
            run_id: "run-1".into(),
            workflow_id: "wf-1".into(),
            project_path: self.project.clone(),
        }
    }
    fn boxes(&self, connection: Rc<dyn BoxConnection>) -> FakeBoxes {
        let boxes = fake_boxes();
        let project = StoredBoxProject { workspace: "ws".into(), name: "app".into(), path: self.project.clone(), ..Default::default() };
        boxes.add(box_record("box-1", |record| record.project = Some(Some(project))), Some(connection));
        boxes
    }
}

fn wait_opts(signal: AbortSignal, deadline_ms: i64) -> SandboxWaitOptions {
    SandboxWaitOptions { deadline_at: Date::from_ms(rt::time::now_ms() + deadline_ms), signal, on_logs: None }
}
fn wait_default() -> SandboxWaitOptions {
    wait_opts(AbortSignal::never(), 30_000)
}

/// A host runner that must not be used for box projects (and records when it is).
#[derive(Default)]
struct HostRunner {
    spawned: RefCell<Vec<SandboxSpawnRequest>>,
}
#[async_trait(?Send)]
impl SandboxRunner for HostRunner {
    async fn spawn(&self, request: SandboxSpawnRequest) -> Result<SandboxHandle> {
        let attempt_dir = request.attempt_dir.clone();
        self.spawned.borrow_mut().push(request);
        Ok(SandboxHandle { pid: 99, starttime: 1, attempt_dir })
    }
    async fn wait(&self, _handle: &SandboxHandle, _opts: SandboxWaitOptions) -> Result<SandboxExit> {
        Ok(SandboxExit { code: Some(0), ..Default::default() })
    }
    fn is_alive(&self, _handle: &SandboxHandle) -> bool {
        false
    }
    async fn read_handle(&self, _attempt_dir: &str) -> Result<Option<SandboxHandle>> {
        Ok(None)
    }
    async fn read_exit(&self, attempt_dir: &str) -> Result<Option<SandboxExit>> {
        let Ok(text) = fs::read_file_to_string(&join(&[attempt_dir, "exit.json"])).await else { return Ok(None) };
        let exit = json::parse(&text)?;
        Ok(Some(SandboxExit { code: exit["code"].as_i64(), ..Default::default() }))
    }
    async fn kill(&self, _handle: &SandboxHandle) -> Result<()> {
        Ok(())
    }
}

/// A box project on this machine (`local_box_connection`), recording every exec.
struct LocalRig {
    connection: Rc<LocalBoxConnection>,
    execs: Rc<RefCell<Vec<BoxExecOptions>>>,
    host: Rc<HostRunner>,
    runner: Rc<dyn DetailedSandboxRunner>,
    boxes: FakeBoxes,
}
fn agent_path() -> BoxSysInfoOverrides {
    BoxSysInfoOverrides { agent_path: Some("/opt/orq/orq-agent".into()), ..Default::default() }
}
fn local_rig(dirs: &Dirs) -> LocalRig {
    let connection = local_box_connection(LocalBoxConnectionOptions { box_id: Some("box-1".into()), sys: agent_path(), ..Default::default() });
    let execs: Rc<RefCell<Vec<BoxExecOptions>>> = Rc::default();
    let (local_exec, seen) = (connection.exec.borrow().clone(), execs.clone());
    connection.exec.replace(Rc::new(move |options| {
        seen.borrow_mut().push(options.clone());
        local_exec(options)
    }));
    let boxes = dirs.boxes(connection.clone());
    let host = Rc::new(HostRunner::default());
    let runner = create_box_aware_sandbox_runner(host.clone(), BoxSandboxDeps::new(boxes.registry.clone(), boxes.hub.clone()));
    LocalRig { connection, execs, host, runner, boxes }
}
impl LocalRig {
    fn detached(&self) -> BoxExecOptions {
        self.execs.borrow().iter().find(|exec| exec.detach.is_some()).cloned().unwrap()
    }
    /// The exit, stdout and stderr.
    async fn run(&self, request: SandboxSpawnRequest) -> (SandboxExit, String, String) {
        let dir = request.attempt_dir.clone();
        let handle = self.runner.spawn(request).await.unwrap();
        let exit = self.runner.wait(&handle, wait_default()).await.unwrap();
        let read = async |name: &str| fs::read_file_to_string(&join(&[&dir, name])).await.unwrap_or_default();
        (exit, read("stdout.log").await, read("stderr.log").await)
    }
}

async fn read_json(dir: &str, name: &str) -> Value {
    json::parse(&fs::read_file_to_string(&join(&[dir, name])).await.unwrap()).unwrap()
}

// shell blocks in a box

/// "run detached in the box with the block env, logs and exit on the host"
#[rt::test]
async fn shell_blocks_run_detached_in_the_box_with_the_block_env_logs_and_exit_on_the_host() {
    let dirs = Dirs::new().await;
    let r = local_rig(&dirs);
    let mut request = dirs.request(SandboxKind::Shell, r#"echo "out:$GREETING"; echo "err" >&2; pwd; exit 3"#).await;
    request.env.insert("GREETING".into(), "hi".into());
    let attempt_dir = request.attempt_dir.clone();
    let (exit, stdout, stderr) = r.run(request).await;
    assert_eq!(exit.code, Some(3));
    assert!(!exit.timed_out);
    assert_eq!(stdout, format!("out:hi\n{}\n", dirs.project));
    assert_eq!(stderr, "err\n");
    assert!(r.host.spawned.borrow().is_empty());
    let exit_json = read_json(&attempt_dir, "exit.json").await;
    assert_eq!(exit_json["code"], 3);
    assert_eq!(exit_json["stdoutBytes"], stdout.len());

    let spec = r.detached();
    assert_eq!(spec.command, "bash");
    assert_eq!(spec.args[0], "-c");
    assert_eq!(spec.cwd.as_ref(), Some(&dirs.project));
    let proc_id = spec.detach.unwrap().proc_id;
    assert!(proc_id.starts_with("wf-"));
    let env = spec.env.unwrap();
    assert_eq!(env["TERM"], "dumb");
    assert_eq!(env["ORQUESTER_WORKFLOW_RUN_ID"], "run-1");
    assert_eq!(env["GREETING"], "hi");
    // No git overrides: no credential helper (a box never gets a token), no GIT_SSH_COMMAND over the box's pinned config.
    assert!(!env.contains_key("GIT_CONFIG_COUNT"));
    assert!(!env.contains_key("GIT_SSH_COMMAND"));
    assert!(!env.contains_key("PATH"), "the host PATH is never handed to the box");
    let state = read_json(&attempt_dir, "box.json").await;
    assert_eq!(state["boxId"], "box-1");
    assert_eq!(state["procId"], proc_id);
}

/// "a host project goes to the host runner"
#[rt::test]
async fn a_host_project_goes_to_the_host_runner() {
    let dirs = Dirs::new().await;
    let r = local_rig(&dirs);
    let request = SandboxSpawnRequest { cwd: dirs.root.path().into(), project_path: dirs.root.join("ws/other"), ..dirs.request(SandboxKind::Shell, "true").await };
    r.runner.spawn(request).await.unwrap();
    assert_eq!(r.host.spawned.borrow().len(), 1);
    assert!(r.execs.borrow().is_empty());
}

/// "a box that is not connected fails the spawn with BOX_NOT_READY"
#[rt::test]
async fn a_box_that_is_not_connected_fails_the_spawn_with_box_not_ready() {
    let dirs = Dirs::new().await;
    let r = local_rig(&dirs);
    r.connection.set_connected(false);
    let refused = r.runner.spawn(dirs.request(SandboxKind::Shell, "true").await).await.unwrap_err();
    assert!(refused.message().contains("not connected"), "{refused}");
}

/// "a block whose exit arrives with its spawn still ends"
#[rt::test]
async fn a_block_whose_exit_arrives_with_its_spawn_still_ends() {
    let dirs = Dirs::new().await;
    let r = local_rig(&dirs);
    r.connection.exec.replace(Rc::new(|_| Ok(short_process("done\n", 4))));
    let (exit, stdout, _) = r.run(dirs.request(SandboxKind::Shell, "echo done; exit 4").await).await;
    assert_eq!((exit.code, exit.timed_out, exit.interrupted), (Some(4), false, None));
    assert_eq!(stdout, "done\n");
}

/// "a link that comes up while a block's start awaits the box does not end the block"
#[rt::test]
async fn a_link_that_comes_up_while_a_blocks_start_awaits_the_box_does_not_end_the_block() {
    let dirs = Dirs::new().await;
    let r = local_rig(&dirs);
    let boxes = r.boxes.clone();
    r.connection.exec.replace(Rc::new(move |_| {
        boxes.emit_connection("box-1", true);
        Ok(short_process("done\n", 4))
    }));
    let (exit, stdout, _) = r.run(dirs.request(SandboxKind::Shell, "echo done; exit 4").await).await;
    assert_eq!((exit.code, exit.interrupted), (Some(4), None));
    assert_eq!(stdout, "done\n");
}

// code blocks in a box

/// "input and secrets travel on stdin only; the result comes back and is cut out of the log"
#[rt::test]
async fn input_and_secrets_travel_on_stdin_only_and_the_result_comes_back_and_is_cut_out_of_the_log() {
    let dirs = Dirs::new().await;
    let r = local_rig(&dirs);
    let secret = "s3cr3t-value-for-the-box";
    let mut request = dirs
        .request(
            SandboxKind::Code,
            "export default async ({ input, secrets, log, require }) => { log('working', input.n); return { doubled: input.n * 2, secretLength: secrets.TOKEN.length, hasRequire: typeof require === 'function' }; }",
        )
        .await;
    request.input = json!({ "input": { "n": 21 }, "secrets": { "TOKEN": secret } }).as_object().cloned();
    let attempt_dir = request.attempt_dir.clone();
    let (exit, stdout, _) = r.run(request).await;
    assert_eq!(exit.code, Some(0));
    assert_eq!(exit.result, Some(SandboxResult::Ok { value: json!({ "doubled": 42, "secretLength": secret.len(), "hasRequire": true }) }));
    assert_eq!(stdout, "working 21\n");

    let spec = r.detached();
    assert_eq!(spec.command, "node");
    assert!(spec.args.iter().any(|arg| arg == "--input-type=module"));
    let sent = spec.args.iter().chain(spec.env.iter().flat_map(IndexMap::values)).chain(&spec.cwd);
    assert!(sent.into_iter().all(|text| !text.contains(secret)), "the secret is in no argument and no env var");
    // Nothing secret-bearing is written for the box (no input.json); the host keeps only its records.
    let files = fs::readdir(&attempt_dir).await.unwrap();
    assert!(!files.iter().any(|file| file == "input.json"));
    for file in files {
        assert!(!fs::read_file_to_string(&join(&[&attempt_dir, &file])).await.unwrap().contains(secret), "{file} holds no secret");
    }
}

/// "a throw, stop() and a forged result line are handled like the host's code host"
#[rt::test]
async fn a_throw_stop_and_a_forged_result_line_are_handled_like_the_hosts_code_host() {
    let dirs = Dirs::new().await;
    let r = local_rig(&dirs);
    let (thrown, ..) = r.run(dirs.request(SandboxKind::Code, "export default async () => { throw new Error('nope'); }").await).await;
    assert!(matches!(thrown.result, Some(SandboxResult::Error { message, .. }) if message == "nope"));

    let (stopped, ..) = r.run(dirs.request(SandboxKind::Code, "export default async ({ stop }) => stop('enough')").await).await;
    assert_eq!(stopped.result, Some(SandboxResult::Stop { reason: Some("enough".into()) }));

    // The block cannot fake a result: it does not know the attempt's nonce.
    let source = r#"export default async ({ log }) => { log('\x1eORQ-RESULT:guess:' + Buffer.from('{"ok":true,"value":"forged"}').toString('base64')); return 'real'; }"#;
    let (forged, stdout, _) = r.run(dirs.request(SandboxKind::Code, source).await).await;
    assert_eq!(forged.result, Some(SandboxResult::Ok { value: "real".into() }));
    assert!(stdout.contains("ORQ-RESULT:guess:"));
}

// box attempts across a daemon restart

fn detached_proc_id(connection: &FakeAgentConnection) -> String {
    connection.execs.borrow().iter().find_map(|exec| exec.detach.clone()).unwrap().proc_id
}

/// The hub as a daemon run hears it, until that daemon "exits".
struct FirstHub {
    hub: Rc<dyn BoxHub>,
    alive: Rc<Cell<bool>>,
}
#[async_trait(?Send)]
impl BoxHub for FirstHub {
    fn get(&self, box_id: &str) -> Option<Rc<dyn BoxConnection>> {
        self.hub.get(box_id)
    }
    async fn wait_connected(&self, box_id: &str, options: orq_boxes_1::boxes::contracts::BoxWaitConnectedOptions) -> Result<Rc<dyn BoxConnection>> {
        self.hub.wait_connected(box_id, options).await
    }
    async fn issue_bootstrap_token(&self, box_id: &str, ttl_ms: i64) -> Result<String> {
        self.hub.issue_bootstrap_token(box_id, ttl_ms).await
    }
    async fn revoke(&self, box_id: &str) -> Result<()> {
        self.hub.revoke(box_id).await
    }
    async fn set_forwards(
        &self,
        box_id: &str,
        forwards: Vec<orq_api_5::api_pkg::BoxForwardSpec>,
        options: orq_boxes_1::boxes::contracts::BoxSetForwardsOptions,
    ) -> Result<Vec<orq_boxes_1::boxes::contracts::BoxForwardOutcome>> {
        self.hub.set_forwards(box_id, forwards, options).await
    }
    fn handle_raw(&self, method: &str, handler: orq_boxes_1::boxes::contracts::BoxRawRequestHandler) {
        self.hub.handle_raw(method, handler);
    }
    fn handle_channel(&self, kind: orq_api_5::api_pkg::BoxChannelKind, handler: orq_boxes_1::boxes::contracts::BoxChannelHandler) {
        self.hub.handle_channel(kind, handler);
    }
    fn on_connection_change(&self, listener: Rc<dyn Fn(&str, bool)>) -> rt::events::Subscription {
        let alive = self.alive.clone();
        self.hub.on_connection_change(Rc::new(move |box_id, connected| {
            if alive.get() {
                listener(box_id, connected);
            }
        }))
    }
}

/// "a fresh runner re-adopts the attempt and reattaches from the recorded offset"
#[rt::test]
async fn a_fresh_runner_re_adopts_the_attempt_and_reattaches_from_the_recorded_offset() {
    let dirs = Dirs::new().await;
    let connection = fake_agent_connection(FakeAgentConnectionOptions { sys: agent_path(), ..Default::default() });
    let boxes = dirs.boxes(connection.clone());
    let host = Rc::new(HostRunner::default());
    // The first daemon run's runner stops hearing the hub when that daemon "exits".
    let first_alive = Rc::new(Cell::new(true));
    let first_hub = Rc::new(FirstHub { hub: boxes.hub.clone(), alive: first_alive.clone() });
    let first = create_box_aware_sandbox_runner(host.clone(), BoxSandboxDeps::new(boxes.registry.clone(), first_hub));
    let request = dirs.request(SandboxKind::Shell, "long-running").await;
    let attempt_dir = request.attempt_dir.clone();
    let handle = first.spawn(request).await.unwrap();
    let control = connection.proc(&detached_proc_id(&connection)).unwrap();

    // Output before the "restart" is written by the first runner as it streams.
    let logged = Deferred::new();
    let seen = logged.clone();
    let on_logs: LogListener = Rc::new(move |stdout, _| {
        if stdout == "before\n".len() as i64 {
            seen.resolve(());
        }
    });
    let (waiter, waited_handle) = (first.clone(), handle.clone());
    rt::spawn(async move { _ = waiter.wait(&waited_handle, SandboxWaitOptions { on_logs: Some(on_logs), ..wait_default() }).await }).detach();
    control.write("before\n", FakeProcStream::Stdout);
    logged.promise().await;

    // The daemon goes away; the work keeps running and finishes in the box.
    first_alive.set(false);
    connection.drop_link();
    control.write("during\n", FakeProcStream::Stdout);
    control.write("oops\n", FakeProcStream::Stderr);
    control.exit(Some(0), None);

    let second = create_box_aware_sandbox_runner(host, BoxSandboxDeps::new(boxes.registry.clone(), boxes.hub.clone()));
    assert!(second.is_alive(&handle), "unknown until the box answers");
    let (waiter, waited_handle) = (second.clone(), handle.clone());
    let waited = rt::spawn(async move { waiter.wait(&waited_handle, wait_default()).await });
    connection.restore_link();
    assert_eq!(waited.await.unwrap().code, Some(0));
    assert_eq!(fs::read_file_to_string(&join(&[&attempt_dir, "stdout.log"])).await.unwrap(), "before\nduring\n");
    assert_eq!(fs::read_file_to_string(&join(&[&attempt_dir, "stderr.log"])).await.unwrap(), "oops\n");
    assert!(!second.is_alive(&handle));
    assert_eq!(second.read_exit(&attempt_dir).await.unwrap().unwrap().code, Some(0));
    assert!(connection.calls.borrow().iter().any(|call| call.method == "proc.release"));
}

fn result_line(nonce: &str, result: &Value) -> String {
    format!("\x1eORQ-RESULT:{nonce}:{}\n", base64::encode(json::stringify(result)))
}
async fn nonce_of(attempt_dir: &str) -> String {
    read_json(attempt_dir, "box.json").await["nonce"].as_str().unwrap().to_owned()
}

/// "stderr that arrives behind a held result line neither costs the result nor is logged twice after a restart"
#[rt::test]
async fn stderr_that_arrives_behind_a_held_result_line_neither_costs_the_result_nor_is_logged_twice_after_a_restart() {
    let dirs = Dirs::new().await;
    let connection = fake_agent_connection(FakeAgentConnectionOptions::default());
    let boxes = dirs.boxes(connection.clone());
    let first_alive = Rc::new(Cell::new(true));
    let first_hub = Rc::new(FirstHub { hub: boxes.hub.clone(), alive: first_alive.clone() });
    let first = create_box_aware_sandbox_runner(Rc::new(HostRunner::default()), BoxSandboxDeps::new(boxes.registry.clone(), first_hub));
    let request = dirs.request(SandboxKind::Code, "export default 1").await;
    let attempt_dir = request.attempt_dir.clone();
    let handle = first.spawn(request).await.unwrap();
    let control = connection.proc(&detached_proc_id(&connection)).unwrap();
    let line = result_line(&nonce_of(&attempt_dir).await, &json!({ "ok": true, "value": "kept" }));

    let (stdout_kept, stderr_kept) = (Deferred::new(), Deferred::new());
    let (out, err) = (stdout_kept.clone(), stderr_kept.clone());
    let on_logs: LogListener = Rc::new(move |stdout, stderr| {
        if stdout == "log\n".len() as i64 {
            out.resolve(());
        }
        if stderr == "late\n".len() as i64 {
            err.resolve(());
        }
    });
    let waited_handle = handle.clone();
    rt::spawn(async move { _ = first.wait(&waited_handle, SandboxWaitOptions { on_logs: Some(on_logs), ..wait_default() }).await }).detach();
    control.write(format!("log\n{}", &line[..40]), FakeProcStream::Stdout);
    stdout_kept.promise().await;
    control.write("late\n", FakeProcStream::Stderr);
    stderr_kept.promise().await;

    // The daemon restarts with the result line half read.
    first_alive.set(false);
    connection.drop_link();
    control.write("later\n", FakeProcStream::Stderr);
    control.write(&line[40..], FakeProcStream::Stdout);
    control.exit(Some(0), None);
    let second = create_box_aware_sandbox_runner(Rc::new(HostRunner::default()), BoxSandboxDeps::new(boxes.registry.clone(), boxes.hub.clone()));
    let waited = rt::spawn(async move { second.wait(&handle, wait_default()).await });
    connection.restore_link();
    assert_eq!(waited.await.unwrap().result, Some(SandboxResult::Ok { value: "kept".into() }));
    assert_eq!(fs::read_file_to_string(&join(&[&attempt_dir, "stdout.log"])).await.unwrap(), "log\n");
    assert_eq!(fs::read_file_to_string(&join(&[&attempt_dir, "stderr.log"])).await.unwrap(), "late\nlater\n");
}

/// "a block whose start, then whose reattach, loses the link unconfirmed is followed once the box is back"
#[rt::test]
async fn a_block_whose_start_then_whose_reattach_loses_the_link_unconfirmed_is_followed_once_the_box_is_back() {
    let dirs = Dirs::new().await;
    let connection = fake_agent_connection(FakeAgentConnectionOptions {
        behavior: Some(Rc::new(|control| {
            let control = Rc::downgrade(control);
            // The box's code host: it answers once it was given its input.
            let on_input = move |data: &str| {
                let Some(control) = control.upgrade() else { return };
                let input = json::parse(data).unwrap();
                control.write(result_line(input["nonce"].as_str().unwrap(), &json!({ "ok": true, "value": "done" })), FakeProcStream::Stdout);
                control.exit(Some(0), None);
            };
            FakeProcHandlers { on_input: Some(Rc::new(on_input)), ..Default::default() }
        })),
        ..Default::default()
    });
    let boxes = dirs.boxes(connection.clone());
    let runner = create_box_aware_sandbox_runner(Rc::new(HostRunner::default()), BoxSandboxDeps::new(boxes.registry.clone(), boxes.hub.clone()));
    connection.withhold_opens(2);
    let started = connection.next_exec(|spec| spec.detach.is_some());
    let (spawner, request) = (runner.clone(), dirs.request(SandboxKind::Code, "export default 1").await);
    let spawning = rt::spawn(async move { spawner.spawn(request).await });
    started.await;
    connection.drop_link();
    let handle = spawning.await.unwrap();
    let waiting = rt::spawn(async move { runner.wait(&handle, wait_default()).await });

    let reattaching = connection.next_call("proc.list");
    connection.restore_link();
    reattaching.await;
    // Gone and back before the reattach hears of it.
    connection.drop_link();
    connection.restore_link();
    let exit = waiting.await.unwrap();
    assert_eq!((exit.code, exit.interrupted), (Some(0), None));
    assert_eq!(exit.result, Some(SandboxResult::Ok { value: "done".into() }));
}

/// "a code block whose input was not sent before the restart is killed and ends as interrupted"
#[rt::test]
async fn a_code_block_whose_input_was_not_sent_before_the_restart_ends_as_interrupted() {
    let dirs = Dirs::new().await;
    let connection = fake_agent_connection(FakeAgentConnectionOptions::default());
    let boxes = dirs.boxes(connection.clone());
    let first_alive = Rc::new(Cell::new(true));
    let first_hub = Rc::new(FirstHub { hub: boxes.hub.clone(), alive: first_alive.clone() });
    let first = create_box_aware_sandbox_runner(Rc::new(HostRunner::default()), BoxSandboxDeps::new(boxes.registry.clone(), first_hub));
    connection.withhold_opens(1);
    let started = connection.next_exec(|spec| spec.detach.is_some());
    let request = dirs.request(SandboxKind::Code, "export default 1").await;
    let spawning = rt::spawn(async move { first.spawn(request).await });
    started.await;
    connection.drop_link();
    let handle = spawning.await.unwrap();

    // The daemon restarts with the process waiting for its input.
    first_alive.set(false);
    let second = create_box_aware_sandbox_runner(Rc::new(HostRunner::default()), BoxSandboxDeps::new(boxes.registry.clone(), boxes.hub.clone()));
    let waiting = rt::spawn(async move { second.wait(&handle, wait_default()).await });
    let released = connection.next_call("proc.release");
    connection.restore_link();
    assert_eq!(waiting.await.unwrap().interrupted, Some(true));
    released.await;
    assert_eq!(connection.detached_procs().len(), 0, "killed and released in the box");
}

/// "an attempt whose end cannot be written down still ends, with its result"
#[rt::test]
async fn an_attempt_whose_end_cannot_be_written_down_still_ends_with_its_result() {
    let dirs = Dirs::new().await;
    let connection = fake_agent_connection(FakeAgentConnectionOptions::default());
    let boxes = dirs.boxes(connection.clone());
    let runner = create_box_aware_sandbox_runner(Rc::new(HostRunner::default()), BoxSandboxDeps::new(boxes.registry.clone(), boxes.hub.clone()));
    let request = dirs.request(SandboxKind::Code, "export default 1").await;
    let attempt_dir = request.attempt_dir.clone();
    let handle = runner.spawn(request).await.unwrap();
    let control = connection.proc(&detached_proc_id(&connection)).unwrap();
    let line = result_line(&nonce_of(&attempt_dir).await, &json!({ "ok": true, "value": 1 }));
    let waiting = rt::spawn(async move { runner.wait(&handle, wait_default()).await });
    // The wait must hold the attempt before its directory goes.
    rt::promise::after_microtasks(12).await;
    fs::rm(&attempt_dir, RmOptions::RECURSIVE_FORCE).await.unwrap();
    control.write(line, FakeProcStream::Stdout);
    control.exit(Some(0), None);
    let exit = waiting.await.unwrap();
    assert_eq!(exit.code, Some(0));
    assert_eq!(exit.result, Some(SandboxResult::Ok { value: 1.into() }));
}

/// "the deadline SIGTERMs the box process and records a timeout; a cancel records a cancel"
#[rt::test]
async fn the_deadline_sigterms_the_box_process_and_records_a_timeout_and_a_cancel_records_a_cancel() {
    let dirs = Dirs::new().await;
    let connection = fake_agent_connection(FakeAgentConnectionOptions::default());
    let boxes = dirs.boxes(connection);
    let runner = create_box_aware_sandbox_runner(Rc::new(HostRunner::default()), BoxSandboxDeps::new(boxes.registry.clone(), boxes.hub.clone()));

    let timed = runner.spawn(dirs.request(SandboxKind::Shell, "sleep").await).await.unwrap();
    let timed_exit = runner.wait(&timed, wait_opts(AbortSignal::never(), 0)).await.unwrap();
    assert!(timed_exit.timed_out);
    assert_eq!(timed_exit.signal.as_deref(), Some("SIGTERM"));

    let cancelled = runner.spawn(dirs.request(SandboxKind::Shell, "sleep").await).await.unwrap();
    let abort = AbortController::new();
    let (waiter, signal) = (runner.clone(), abort.signal());
    let waiting = rt::spawn(async move { waiter.wait(&cancelled, wait_opts(signal, 30_000)).await });
    abort.abort();
    let cancel_exit = waiting.await.unwrap();
    assert_eq!(cancel_exit.cancelled, Some(true));
    assert!(!cancel_exit.timed_out);
}

/// A manual clock: the deadline, grace and backstop fire when the test says so.
#[derive(Default)]
struct ManualClock {
    timers: Rc<RefCell<Vec<(u64, Box<dyn FnOnce()>)>>>,
    next: Cell<u64>,
}
impl Clock for ManualClock {
    fn now(&self) -> Date {
        Date::now()
    }
    fn set_timeout(&self, f: Box<dyn FnOnce()>, _ms: i64) -> ClockTimer {
        let id = self.next.replace(self.next.get() + 1);
        self.timers.borrow_mut().push((id, f));
        let timers = self.timers.clone();
        ClockTimer::new(move || {
            let cancelled = {
                let mut timers = timers.borrow_mut();
                timers.iter().position(|(own, _)| *own == id).map(|at| timers.remove(at))
            };
            drop(cancelled);
        })
    }
}
impl ManualClock {
    fn run_all(&self) {
        loop {
            let next = {
                let mut timers = self.timers.borrow_mut();
                if timers.is_empty() { return } else { timers.remove(0) }
            };
            next.1();
        }
    }
}

/// "an attempt given up while its box is away is SIGKILLed and released once it is back, retried until that succeeds"
#[rt::test]
async fn an_attempt_given_up_while_its_box_is_away_is_sigkilled_and_released_once_it_is_back() {
    let dirs = Dirs::new().await;
    // The process ignores the first SIGKILL it is sent (a link that drops mid-kill), then dies.
    let kills = Rc::new(Cell::new(0));
    let first_kill_seen = Deferred::new();
    let (killed, first_kill) = (kills.clone(), first_kill_seen.promise());
    let connection = fake_agent_connection(FakeAgentConnectionOptions {
        behavior: Some(Rc::new(move |control| {
            let (killed, seen, control) = (killed.clone(), first_kill_seen.clone(), Rc::downgrade(control));
            let on_signal = move |signal: &str| {
                if signal != "SIGKILL" {
                    return;
                }
                killed.set(killed.get() + 1);
                if killed.get() == 1 {
                    seen.resolve(());
                } else if let Some(control) = control.upgrade() {
                    control.exit(None, Some("SIGKILL"));
                }
            };
            FakeProcHandlers { on_signal: Some(Rc::new(on_signal)), ..Default::default() }
        })),
        ..Default::default()
    });
    let boxes = dirs.boxes(connection.clone());
    let clock = Rc::new(ManualClock::default());
    let deps = BoxSandboxDeps { clock: Some(clock.clone()), ..BoxSandboxDeps::new(boxes.registry.clone(), boxes.hub.clone()) };
    let runner = create_box_aware_sandbox_runner(Rc::new(HostRunner::default()), deps);
    let handle = runner.spawn(dirs.request(SandboxKind::Shell, "sleep").await).await.unwrap();
    let proc_id = detached_proc_id(&connection);
    let listed = |running: bool| connection.detached_procs().iter().any(|proc| proc.proc_id == proc_id && (!running || proc.running));

    // The box goes away; the deadline passes and the attempt is given up.
    connection.drop_link();
    let waiter = runner.clone();
    let waiting = rt::spawn(async move { waiter.wait(&handle, wait_opts(AbortSignal::never(), 0)).await });
    clock.run_all();
    assert_eq!(waiting.await.unwrap().interrupted, Some(true));
    assert!(listed(true), "still running in the box");

    // Back: the first SIGKILL is lost with the link, so the process is still owed.
    connection.restore_link();
    first_kill.await;
    connection.drop_link();
    assert!(listed(false), "kept while not confirmed");

    // Next connect: killed, seen to exit, released.
    let released = connection.next_call("proc.release");
    connection.restore_link();
    released.await;
    assert_eq!(kills.get(), 2);
    assert!(!listed(false), "released from the box");
}

/// "a box destroyed under a running attempt ends it as interrupted"
#[rt::test]
async fn a_box_destroyed_under_a_running_attempt_ends_it_as_interrupted() {
    let dirs = Dirs::new().await;
    let connection = fake_agent_connection(FakeAgentConnectionOptions::default());
    let boxes = dirs.boxes(connection.clone());
    let runner = create_box_aware_sandbox_runner(Rc::new(HostRunner::default()), BoxSandboxDeps::new(boxes.registry.clone(), boxes.hub.clone()));
    let handle = runner.spawn(dirs.request(SandboxKind::Shell, "sleep").await).await.unwrap();
    let (waiter, waited) = (runner.clone(), handle.clone());
    let waiting = rt::spawn(async move { waiter.wait(&waited, wait_default()).await });
    connection.drop_link();
    boxes.update("box-1", |record| record.state = "destroyed".into());
    assert_eq!(waiting.await.unwrap().interrupted, Some(true));
    assert!(!runner.is_alive(&handle));
}

/// "the result filter finds the line across any chunking and holds only what may start it"
#[rt::test]
async fn the_result_filter_finds_the_line_across_any_chunking_and_holds_only_what_may_start_it() {
    let nonce = "n0nce";
    let line = format!("\x1eORQ-RESULT:{nonce}:{}\n", base64::encode(r#"{"ok":true,"value":1}"#));
    let stream = format!("log line\npartial\x1e{line}").into_bytes();
    for size in (1..=stream.len()).step_by(3) {
        let mut filter = ResultLineFilter::new(nonce, 1024);
        let mut kept = Vec::new();
        for chunk in stream.chunks(size) {
            kept.extend_from_slice(&filter.push(chunk));
        }
        kept.extend_from_slice(&filter.flush());
        assert_eq!(kept, b"log line\npartial\x1e", "chunk size {size}");
        assert_eq!(filter.result.as_deref(), Some(r#"{"ok":true,"value":1}"#));
        assert_eq!(filter.held(), 0);
    }
    let mut holding = ResultLineFilter::new(nonce, 1024);
    assert_eq!(holding.push(b"text\x1eORQ"), "text");
    assert_eq!(holding.held(), 4);
    assert_eq!(holding.push(b" not it"), "\x1eORQ not it");
    assert_eq!(holding.held(), 0);
}
