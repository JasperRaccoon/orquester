//! Port of apps/daemon/src/boxes/hub/agent.integration.test.ts
//!
//! The real `orq-agent` (built from apps/box-agent with Go) against a hub on an ephemeral loopback port. The "box" is this machine. A cuttable TCP proxy
//! sits between them to drop the link on demand. Every test has a hub and an agent of its own; it passes without checking anything when Go is not
//! installed.
use super::test_helpers::{CuttableProxy, HubServer, MemoryRecords, build_test_agent, start_cuttable_proxy, start_hub_server};
use super::{BoxAgentBuild, BoxAgentBuilds, BoxHubDeps, BoxHubServer, BoxRecordStore, create_box_hub};
use async_trait::async_trait;
use orq_agent_host_orchestration_1::agent_host::boxes::remote_child::{BoxProviderChild, SpawnBoxChildOptions, spawn_box_child};
use orq_api_5::api_pkg::{
    BoxAgentShutdownParams, BoxChannelKind, BoxChannelSpec, BoxDetachSpec, BoxForwardSpec, BoxForwardUnlistenParams, BoxFsChange, BoxFsChangeEvent,
    BoxFsChangeType, BoxFsChmodParams, BoxFsKind, BoxFsMkdirParams, BoxFsRenameParams, BoxFsRmParams, BoxFsStatParams, BoxFsSymlinkParams,
    BoxFsUnwatchParams, BoxFsWatchParams, BoxGhConfig, BoxGitCredentialOperation, BoxGitCredentialResult, BoxNoParams, BoxOs, BoxPathParams,
    BoxProcReleaseParams, BoxProcSignalParams, BoxPtySpec, BoxTarCompression, BoxTokenAgent, BoxTokenGetResult, box_methods,
};
use orq_boxes_1::boxes::contracts::{
    BoxChannelHandler, BoxConnection, BoxConnectionExt, BoxExecOptions, BoxExit, BoxForwardOutcome, BoxForwardToHostOptions, BoxHub, BoxHubExt, BoxProcess,
    BoxProcessExt, BoxReadFileOptions, BoxReadTarOptions, BoxRequestOptions, BoxSetForwardsOptions, BoxWaitConnectedOptions, BoxWriteFileOptions,
    BoxWriteTarOptions,
};
use orq_boxes_client_1::boxes::client::{BoxRelayConnection, ConnectBoxRelayOptions, connect_box_relay};
use orq_boxes_remote_2::boxes::remote::gh_api::{BoxGhAccount, BoxGhApiDeps, register_box_gh_api};
use orq_config_3::config_pkg::{GitProviderId, StoredBoxProject, box_socket_path};
use rt::fs::MkdirOptions;
use rt::net::{Server, ServerOptions, Socket, create_connection, create_server};
use rt::process::{ChildProcess, SIGKILL, SIGTERM, SpawnOptions, SpawnSyncOptions, Stdio, spawn, spawn_sync};
use rt::stream::{PassThrough, Readable};
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, Error, Promise, Result, re};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError, Weak};

const BOX_ID: &str = "box-it-000001";

// Helpers

#[derive(Clone, Debug, PartialEq)]
struct Ran {
    stdout: String,
    stderr: String,
    code: Option<i64>,
    signal: Option<String>,
}

fn gather(readable: &Readable) -> Rc<RefCell<Vec<u8>>> {
    let all: Rc<RefCell<Vec<u8>>> = Rc::default();
    let into = all.clone();
    readable.on_data(move |chunk| into.borrow_mut().extend_from_slice(chunk));
    all
}
fn lossy(bytes: &RefCell<Vec<u8>>) -> String {
    String::from_utf8_lossy(&bytes.borrow()).into_owned()
}

/// The process's output and end, `input` being all it reads.
async fn run_with(process: Result<Rc<dyn BoxProcess>>, input: Option<&str>) -> Result<Ran> {
    let process = process?;
    let (stdout, stderr) = (gather(&process.stdout()), gather(&process.stderr()));
    let done: Deferred<Result<BoxExit>> = Deferred::new();
    let (failed, exited) = (done.clone(), done.clone());
    process.once_error(move |error| _ = failed.reject(error.clone()));
    process.once_exit(move |code, signal| _ = exited.resolve(Ok(BoxExit { code, signal: signal.map(str::to_owned) })));
    if let Some(input) = input {
        process.stdin().end_with(input);
    }
    let BoxExit { code, signal } = done.promise().await?;
    // Let buffered output reach the listeners before resolving.
    rt::promise::tick().await;
    Ok(Ran { stdout: lossy(&stdout), stderr: lossy(&stderr), code, signal })
}
async fn run(process: Result<Rc<dyn BoxProcess>>) -> Ran {
    run_with(process, None).await.unwrap()
}

/// Resolves once `readable` has produced output containing `text`.
fn wait_for_text(readable: &Readable, text: &'static str) -> Promise<Result<String>> {
    let found: Deferred<Result<String>> = Deferred::new();
    let (resolved, failed, seen) = (found.clone(), found.clone(), RefCell::new(String::new()));
    readable.on_data(move |chunk| {
        if resolved.is_settled() {
            return;
        }
        seen.borrow_mut().push_str(&String::from_utf8_lossy(chunk));
        if seen.borrow().contains(text) {
            resolved.resolve(Ok(seen.borrow().clone()));
        }
    });
    readable.once_error(move |error| _ = failed.reject(error.clone()));
    found.promise()
}

fn wait_status(connection: &dyn BoxConnection, wanted: bool) -> Promise<()> {
    let reached = Deferred::new();
    let resolved = reached.clone();
    connection.on_status(Rc::new(move |connected| {
        if connected == wanted {
            resolved.resolve(());
        }
    }));
    reached.promise()
}
/// The link has dropped and come back.
fn wait_reconnected(connection: &dyn BoxConnection) -> Promise<()> {
    let back = Deferred::new();
    let (resolved, dropped) = (back.clone(), std::cell::Cell::new(false));
    connection.on_status(Rc::new(move |connected| {
        if !connected {
            dropped.set(true);
        } else if dropped.get() {
            resolved.resolve(());
        }
    }));
    back.promise()
}

async fn echo_server() -> Server {
    let server = create_server(ServerOptions::default(), |socket| {
        socket.on_error(|_| {});
        socket.as_duplex().pipe(socket.as_duplex());
    });
    server.listen((0, "127.0.0.1")).await.unwrap();
    server
}
/// A port nothing listens on, kept until the guard is dropped: a connection accepted on it stays open, so Linux gives the port to nobody else,
/// while orq-agent may still listen on it by its number.
struct HeldPort {
    port: u16,
    client: Socket,
    held: Socket,
}
impl HeldPort {
    async fn new() -> Self {
        let accepted = Deferred::new();
        let accept = accepted.clone();
        let server = create_server(ServerOptions::default(), move |socket| {
            accept.resolve(socket.clone());
        });
        server.listen((0, "127.0.0.1")).await.unwrap();
        let port = server.port();
        let client = create_connection((port, "127.0.0.1"));
        let held = accepted.promise().await;
        // It stops listening at once; the promise is of the connection's end.
        server.close().detach();
        Self { port, client, held }
    }
}
impl Drop for HeldPort {
    fn drop(&mut self) {
        self.client.destroy();
        self.held.destroy();
    }
}
async fn round_trip(port: u16, payload: &'static str) -> Result<String> {
    let socket = create_connection((port, "127.0.0.1"));
    let sending = socket.clone();
    socket.once_connect(move || sending.end_with(payload));
    socket.as_duplex().collect_text().await
}
/// A box-opened channel piped to the echo server at `port`.
fn to_echo(port: u16) -> BoxChannelHandler {
    Rc::new(move |_, spec, stream| {
        assert!(matches!(spec, BoxChannelSpec::HostTcp { .. }));
        let upstream = create_connection((port, "127.0.0.1"));
        stream.pipe(upstream.as_duplex()).pipe(&stream);
        let (channel, socket) = (stream.clone(), upstream.clone());
        upstream.on_error(move |_| channel.destroy());
        stream.on_error(move |_| socket.destroy());
        Ok(())
    })
}

/// A running `orq-agent`, killed when dropped.
struct Agent {
    child: ChildProcess,
    logs: Rc<RefCell<Vec<u8>>>,
}
impl Agent {
    fn start(binary: &str, own: &[(&str, &str)]) -> Self {
        // A test running inside a real box must not inherit that box's identity or login inputs.
        // In particular, ORQ_BOX_ID would override this fixture's persisted identity after restart.
        let mut env = rt::process::env();
        env.retain(|name, _| !name.starts_with("ORQ_"));
        for (name, value) in own {
            env.insert((*name).into(), (*value).into());
        }
        let options = SpawnOptions { env: Some(env), stdio: vec![Stdio::Ignore, Stdio::Ignore, Stdio::Pipe].into(), ..Default::default() };
        let child = spawn(binary, &["run"], options).unwrap();
        let logs = gather(&child.stderr());
        Self { child, logs }
    }
    async fn exited(&self) -> Option<i64> {
        self.child.exited().await.unwrap().code
    }
    fn logs(&self) -> String {
        lossy(&self.logs)
    }
}
impl Drop for Agent {
    fn drop(&mut self) {
        if self.child.is_running() {
            self.child.kill(SIGKILL);
        }
    }
}

/// `orq-agent` at version `it-1`, one build for the tests running now.
struct Built(TempDir);
impl Built {
    fn path(&self) -> String {
        self.0.join("orq-agent")
    }
    /// `None` when Go is not installed. The tests build one after another: each waits here, on its own thread.
    #[allow(clippy::await_holding_lock)]
    async fn get() -> Option<Arc<Self>> {
        static BUILT: Mutex<Weak<Built>> = Mutex::new(Weak::new());
        let mut last = BUILT.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(built) = last.upgrade() {
            return Some(built);
        }
        let built = Arc::new(Self(temp_dir("orq-it-bin-")));
        if !build_test_agent(&built.path(), "it-1").await.unwrap() {
            return None;
        }
        *last = Arc::downgrade(&built);
        Some(built)
    }
}

/// The builds a hub offers: a version, and a build for any platform when there is one.
struct Builds {
    version: &'static str,
    build: Option<BoxAgentBuild>,
}
#[async_trait(?Send)]
impl BoxAgentBuilds for Builds {
    async fn current(&self) -> Result<Option<String>> {
        Ok(Some(self.version.into()))
    }
    async fn resolve(&self, platform: &str) -> Result<Option<BoxAgentBuild>> {
        Ok(self.build.clone().map(|build| BoxAgentBuild { platform: platform.into(), ..build }))
    }
}
fn hub_deps(root: &TempDir, records: &Rc<MemoryRecords>, builds: Builds) -> BoxHubDeps {
    let unused = Rc::new(|_, _, _| Box::pin(async { Ok(Err("unused".to_owned())) }) as _);
    BoxHubDeps { builds: Some(Rc::new(builds)), ..BoxHubDeps::new(root.path(), records.clone(), unused, Rc::new(Vec::new)) }
}

/// A hub, the proxy in front of it, and an agent linked through it.
struct World {
    agent: RefCell<Agent>,
    connection: Rc<dyn BoxConnection>,
    records: Rc<MemoryRecords>,
    hub: Rc<dyn BoxHubServer>,
    server: HubServer,
    proxy: Rc<CuttableProxy>,
    echo: Server,
    data_dir: String,
    work: String,
    /// The `gh` login the hub welcomes the box with (read at every connect).
    gh_login: Rc<RefCell<Option<BoxGhConfig>>>,
    root: TempDir,
    built: Arc<Built>,
}
impl World {
    async fn new() -> Option<Self> {
        let Some(built) = Built::get().await else {
            eprintln!("Go toolchain not installed");
            return None;
        };
        let root = temp_dir("orq-it-");
        let records = MemoryRecords::new();
        records.add(BOX_ID, |_| {});
        let gh_login = Rc::new(RefCell::new(Some(BoxGhConfig { host: "github.com".into(), user: "octocat".into() })));
        let login = gh_login.clone();
        let hub = create_box_hub(BoxHubDeps {
            gh_login: Some(Rc::new(move |_| {
                let login = login.borrow().clone();
                Box::pin(async move { Ok(login) })
            })),
            ..hub_deps(&root, &records, Builds { version: "it-1", build: None })
        });
        let server = start_hub_server(hub.clone()).await.unwrap();
        let proxy = start_cuttable_proxy(server.port).await.unwrap();
        let (data_dir, work) = (root.join("agent-data"), root.join("work"));
        mkdir(&work).await;
        let token_file = root.write("bootstrap-token", hub.issue_bootstrap_token(BOX_ID, 10 * 60_000).await.unwrap());
        rt::fs::chmod(&token_file, 0o600).await.unwrap();
        let echo = echo_server().await;
        let agent = Agent::start(
            &built.path(),
            &[
                ("ORQ_DAEMON_URL", &format!("http://127.0.0.1:{}", proxy.port)),
                ("ORQ_BOOTSTRAP_TOKEN_FILE", &token_file),
                ("ORQ_DATA_DIR", &data_dir),
                ("FOO", "from-parent"),
            ],
        );
        let connection = hub.wait_connected(BOX_ID, connect_timeout()).await.unwrap_or_else(|error| panic!("{error:?}\n{}", agent.logs()));
        Some(Self { agent: RefCell::new(agent), connection, records, hub, server, proxy, echo, data_dir, work, gh_login, root, built })
    }
    async fn close(self) {
        let running = self.agent.borrow().child.is_running();
        if running {
            self.agent.borrow().child.kill(SIGKILL);
        }
        self.proxy.close().await;
        self.hub.close().await;
        self.server.app.close().await.unwrap();
        // Not awaited: a connection a test left open would keep it from closing.
        self.echo.close().detach();
    }
    fn in_work(&self, relative: &str) -> String {
        rt::path::join(&[&self.work, relative])
    }
    fn exec(&self, command: &str, args: &[&str]) -> Result<Rc<dyn BoxProcess>> {
        self.connection.exec(exec_options(command, args))
    }
    fn agent_path(&self) -> String {
        self.connection.sys().agent_path.clone()
    }
    async fn relay(&self) -> Rc<dyn BoxRelayConnection> {
        connect_box_relay(&box_socket_path(self.root.path(), BOX_ID), ConnectBoxRelayOptions { box_id: BOX_ID.into(), ..Default::default() }).await.unwrap()
    }
    async fn set_forwards(&self, forwards: &[(u16, &str)], relisten: bool) -> Vec<BoxForwardOutcome> {
        let forwards = forwards.iter().map(|(box_port, target)| BoxForwardSpec { box_port: *box_port, target: (*target).into() }).collect();
        self.hub.set_forwards(BOX_ID, forwards, BoxSetForwardsOptions { relisten }).await.unwrap()
    }
}

fn connect_timeout() -> BoxWaitConnectedOptions {
    BoxWaitConnectedOptions { timeout_ms: Some(120_000), ..Default::default() }
}
fn defaults() -> BoxRequestOptions {
    BoxRequestOptions::default()
}
fn exec_options(command: &str, args: &[&str]) -> BoxExecOptions {
    BoxExecOptions { command: command.into(), args: args.iter().map(|arg| (*arg).to_owned()).collect(), ..Default::default() }
}
fn detached(proc_id: &str, buffer_bytes: Option<i64>) -> Option<BoxDetachSpec> {
    Some(BoxDetachSpec { proc_id: proc_id.into(), buffer_bytes })
}
fn released(proc_id: &str) -> BoxProcReleaseParams {
    BoxProcReleaseParams { proc_id: proc_id.into() }
}
fn path(path: &str) -> BoxPathParams {
    BoxPathParams { path: path.into() }
}
async fn mkdir(path: &str) {
    rt::fs::mkdir(path, MkdirOptions::RECURSIVE).await.unwrap();
}
async fn read(path: &str) -> String {
    rt::fs::read_file_to_string(path).await.unwrap()
}
async fn permissions(path: &str) -> i64 {
    rt::fs::stat(path).await.unwrap().mode & 0o777
}
#[track_caller]
fn assert_code<T>(result: Result<T>, codes: &[&str]) {
    let error = result.err().expect("an error");
    assert!(error.code().is_some_and(|code| codes.contains(&code)), "{error:?}");
}
fn outcomes(outcomes: &[BoxForwardOutcome]) -> Vec<(u16, Option<String>)> {
    outcomes.iter().map(|outcome| (outcome.box_port, outcome.error.as_ref().and_then(|error| error.code().map(str::to_owned)))).collect()
}
/// `tar -c…` of `<dir>/proj`: its output.
fn tar_of(flags: &str, dir: &str) -> Readable {
    let options = SpawnOptions { stdio: vec![Stdio::Ignore, Stdio::Pipe, Stdio::Ignore].into(), ..Default::default() };
    spawn("tar", &[flags, "-", "-C", dir, "proj"], options).unwrap().stdout()
}

// orq-agent ↔ hub

/// orq-agent ↔ hub › handshake: credential stored 0600, bootstrap file removed, sys info
#[rt::test]
async fn the_handshake_stores_the_credential() {
    let Some(world) = World::new().await else { return };
    let connection = &world.connection;
    assert_eq!(connection.agent_version(), "it-1");
    assert_eq!(connection.sys().os, BoxOs::Linux);
    assert_eq!(connection.sys().data_dir, world.data_dir);
    // orq-agent stores the credential before it serves the link: a round trip orders the checks.
    connection.request(box_methods::ProcList, BoxNoParams {}, defaults()).await.unwrap();
    assert_eq!(permissions(&rt::path::join(&[&world.data_dir, "credential"])).await, 0o600);
    assert_code(rt::fs::stat(&world.root.join("bootstrap-token")).await, &["ENOENT"]);
    assert!(world.records.get(BOX_ID).unwrap().credential_hash.is_some());
    let info = connection.request(box_methods::SysInfo, BoxNoParams {}, defaults()).await.unwrap();
    assert_eq!(info.agent_path, world.built.path());
    let stats = connection.request(box_methods::SysStats, BoxNoParams {}, defaults()).await.unwrap();
    assert!(stats.mem_total_bytes > 0 && stats.disk_total_bytes > 0);
    let ports = connection.request(box_methods::SysPorts, BoxNoParams {}, defaults()).await.unwrap();
    assert!(ports.iter().any(|listening| listening.port == world.echo.port()), "the echo server's port is listed");
    world.close().await;
}

/// orq-agent ↔ hub › exec with pipes: stdin, stdout, stderr, exit code, env merge, shell mode, spawn errors
#[rt::test]
async fn exec_with_pipes() {
    let Some(world) = World::new().await else { return };
    let piped = run_with(world.exec("sh", &["-c", r#"read l; echo "out:$l"; echo err >&2; exit 3"#]), Some("hi\n")).await.unwrap();
    assert_eq!(piped, Ran { stdout: "out:hi\n".into(), stderr: "err\n".into(), code: Some(3), signal: None });

    let script = r#"echo "$FOO-$ADDED-${HOME:-none}-$ORQ_BOX_ID-${ORQ_AGENT_PATH:+agent}-${SSH_AUTH_SOCK:+ssh}-${ORQ_BOOTSTRAP_TOKEN_FILE:-scrubbed}""#;
    let env = run(world.connection.exec(BoxExecOptions {
        env: Some([("FOO".to_owned(), "bar".to_owned()), ("ADDED".to_owned(), "new".to_owned())].into()),
        env_unset: Some(vec!["HOME".into()]),
        cwd: Some(world.work.clone()),
        ..exec_options("sh", &["-c", script])
    }))
    .await;
    assert_eq!(env.stdout, format!("bar-new-none-{BOX_ID}-agent-ssh-scrubbed\n"));

    let shell = run(world.connection.exec(BoxExecOptions {
        shell: Some(true),
        cwd: Some(world.work.clone()),
        ..exec_options("echo $((1+2)) && pwd", &[])
    }))
    .await;
    assert_eq!(shell.stdout, format!("3\n{}\n", world.work));

    let missing = run_with(world.exec("definitely-not-a-command-orq", &[]), None).await;
    assert_code(missing, &["ENOENT"]);

    let killed = world.exec("sleep", &["60"]).unwrap();
    let (spawned, ended) = (Deferred::new(), Deferred::new());
    let (spawn, end) = (spawned.clone(), ended.clone());
    killed.once_spawn(move || _ = spawn.resolve(()));
    killed.once_exit(move |code, signal| _ = end.resolve((code, signal.map(str::to_owned))));
    spawned.promise().await;
    assert!(killed.pid().is_some_and(|pid| pid > 0));
    assert!(killed.kill(Some(SIGTERM)));
    assert_eq!(ended.promise().await, (None, Some("SIGTERM".to_owned())));
    world.close().await;
}

/// orq-agent ↔ hub › exec with a PTY: terminal size, resize
#[rt::test]
async fn exec_with_a_pty() {
    let Some(world) = World::new().await else { return };
    let in_pty = |script: &str, cols: i64, rows: i64| {
        world.connection.exec(BoxExecOptions { pty: Some(BoxPtySpec { cols, rows, term: None }), ..exec_options("sh", &["-c", script]) })
    };
    let sized = run(in_pty("stty size; tty", 100, 30)).await;
    assert!(sized.stdout.contains("30 100"), "{sized:?}");
    assert!(sized.stdout.contains("/dev/pts/"), "{sized:?}");
    assert_eq!(sized.code, Some(0));

    let process = in_pty("echo ready; read x; stty size", 80, 24).unwrap();
    let output = wait_for_text(&process.stdout(), "40 120");
    wait_for_text(&process.stdout(), "ready").await.unwrap();
    process.resize(120, 40);
    // A round trip through the box orders the resize before the input.
    world.connection.request(box_methods::ProcList, BoxNoParams {}, defaults()).await.unwrap();
    process.stdin().write("\n");
    assert!(output.await.unwrap().contains("40 120"));
    world.close().await;
}

/// orq-agent ↔ hub › detached process survives a dropped link and replays on attach
#[rt::test]
async fn a_detached_process_survives_a_dropped_link() {
    let Some(world) = World::new().await else { return };
    let connection = &world.connection;
    let process = connection
        .exec(BoxExecOptions { detach: detached("p1", None), ..exec_options("sh", &["-c", r#"echo one; read x; echo "two:$x""#]) })
        .unwrap();
    wait_for_text(&process.stdout(), "one\n").await.unwrap();
    let left = Deferred::new();
    let leaving = left.clone();
    process.on_detached(move || _ = leaving.resolve(()));
    let up = wait_reconnected(&**connection);
    world.proxy.cut_all();
    left.promise().await;
    up.await;

    let listed = connection.detached_procs().into_iter().find(|listed| listed.proc_id == "p1").unwrap();
    assert!(listed.running, "hello.procs reports the running process");
    assert_eq!(listed.output_bytes, 4);

    let again = connection.attach("p1", 0).unwrap();
    let exited = Deferred::new();
    let exiting = exited.clone();
    again.once_exit(move |code, _| _ = exiting.resolve(code));
    let replayed = wait_for_text(&again.stdout(), "two:x\n");
    wait_for_text(&again.stdout(), "one\n").await.unwrap();
    again.stdin().write("x\n");
    assert_eq!(replayed.await.unwrap(), "one\ntwo:x\n");
    assert_eq!(exited.promise().await, Some(0));
    connection.request(box_methods::ProcRelease, released("p1"), defaults()).await.unwrap();
    let listed = connection.request(box_methods::ProcList, BoxNoParams {}, defaults()).await.unwrap();
    assert!(!listed.iter().any(|listed| listed.proc_id == "p1"));

    // A small ring buffer: the process's own viewer cannot follow output that overwrote itself, and ends with an error instead of skipping; attaching from
    // 0 reports the loss. (The process writes only once its viewer is there, on input.)
    let small = connection
        .exec(BoxExecOptions { detach: detached("p2", Some(8)), ..exec_options("sh", &["-c", "read go; echo 0123456789abcdef; read x"]) })
        .unwrap();
    let (overrun, spawned) = (Deferred::new(), Deferred::new());
    let (failing, spawning) = (overrun.clone(), spawned.clone());
    small.once_error(move |error: &Error| _ = failing.resolve(error.clone()));
    small.once_spawn(move || _ = spawning.resolve(()));
    spawned.promise().await;
    small.stdin().write("go\n");
    assert_eq!(overrun.promise().await.code(), Some("OUTPUT_OVERRUN"));
    let late = connection.attach("p2", 0).unwrap();
    let late_exit = Deferred::new();
    let ending = late_exit.clone();
    late.once_exit(move |_, _| _ = ending.resolve(()));
    assert_eq!(wait_for_text(&late.stdout(), "\n").await.unwrap(), "9abcdef\n");
    assert_eq!(late.output_offset(), Some(17));
    connection.request(box_methods::ProcSignal, BoxProcSignalParams { proc_id: "p2".into(), signal: "SIGKILL".into() }, defaults()).await.unwrap();
    late_exit.promise().await;
    connection.request(box_methods::ProcRelease, released("p2"), defaults()).await.unwrap();
    world.close().await;
}

/// orq-agent ↔ hub › fs requests
#[rt::test]
async fn fs_requests() {
    let Some(world) = World::new().await else { return };
    let connection = &world.connection;
    let at = |relative: &str| rt::path::join(&[&world.work, "fs", relative]);
    let mkdirs = BoxFsMkdirParams { path: at("a/b"), recursive: Some(true), mode: None };
    connection.request(box_methods::FsMkdir, mkdirs, defaults()).await.unwrap();
    rt::fs::write_file(&at("a/f.txt"), "12345").await.unwrap();
    let stat = |path: String, follow_symlinks: Option<bool>| connection.request(box_methods::FsStat, BoxFsStatParams { path, follow_symlinks }, defaults());
    let file = stat(at("a/f.txt"), None).await.unwrap().unwrap();
    assert_eq!((file.kind, file.size, file.mode & 0o170_000), (BoxFsKind::File, 5, 0o100_000));
    assert_eq!(stat(at("missing"), None).await.unwrap(), None);
    let entries = connection.request(box_methods::FsReaddir, path(&at("a")), defaults()).await.unwrap();
    let mut names: Vec<_> = entries.iter().map(|entry| format!("{}:{}", entry.name, entry.kind)).collect();
    names.sort_unstable();
    assert_eq!(names, ["b:dir", "f.txt:file"]);
    let rename = BoxFsRenameParams { from: at("a/f.txt"), to: at("a/g.txt"), ..Default::default() };
    connection.request(box_methods::FsRename, rename, defaults()).await.unwrap();
    connection.request(box_methods::FsChmod, BoxFsChmodParams { path: at("a/g.txt"), mode: 0o600 }, defaults()).await.unwrap();
    assert_eq!(permissions(&at("a/g.txt")).await, 0o600);
    connection.request(box_methods::FsSymlink, BoxFsSymlinkParams { target: "g.txt".into(), path: at("a/link") }, defaults()).await.unwrap();
    assert_eq!(rt::fs::readlink(&at("a/link")).await.unwrap(), "g.txt");
    assert_eq!(connection.request(box_methods::FsRealpath, path(&at("a/link")), defaults()).await.unwrap(), at("a/g.txt"));
    assert_eq!(stat(at("a/link"), Some(false)).await.unwrap().unwrap().kind, BoxFsKind::Symlink);
    assert_code(connection.request(box_methods::FsReaddir, path(&at("nope")), defaults()).await, &["ENOENT"]);
    let remove = |recursive: Option<bool>| BoxFsRmParams { path: at("a"), recursive, force: None };
    assert_code(connection.request(box_methods::FsRm, remove(None), defaults()).await, &["EISDIR"]);
    connection.request(box_methods::FsRm, remove(Some(true)), defaults()).await.unwrap();
    assert_code(rt::fs::stat(&at("a")).await, &["ENOENT"]);
    assert_code(connection.request_raw("nope.method", json!({}), defaults()).await, &["UNKNOWN_METHOD"]);
    world.close().await;
}

/// Watches `path` as `watch_id`; the promise resolves once a change of `target` arrived, the list has every change until then.
fn changes_of(connection: &dyn BoxConnection, watch_id: &'static str, target: &str) -> (Promise<()>, Rc<RefCell<Vec<BoxFsChange>>>) {
    let (arrived, seen, target) = (Deferred::new(), Rc::<RefCell<Vec<BoxFsChange>>>::default(), target.to_owned());
    let (resolved, changes) = (arrived.clone(), seen.clone());
    connection.on_event(
        "fs.change",
        Rc::new(move |data: &Value| {
            let event: BoxFsChangeEvent = rt::json::from_value(data.clone()).unwrap();
            if event.watch_id != watch_id || resolved.is_settled() {
                return;
            }
            changes.borrow_mut().extend(event.changes);
            if changes.borrow().iter().any(|change| change.path == target) {
                resolved.resolve(());
            }
        }),
    );
    (arrived.promise(), seen)
}

/// Resolves once the watch `watch_id` reports a change of `probe`. orq-agent answers `fs.watch` before its native watch is in place, and
/// a file written until then, or while the link is down, is never reported: `probe` is written again until it is. Slower than the
/// agent's debounce, which each change restarts. Fails when the link drops for good.
async fn until_watching(connection: &dyn BoxConnection, watch_id: &'static str, probe: &str) {
    let (watching, _) = changes_of(connection, watch_id, probe);
    while !watching.is_settled() {
        rt::fs::write_file(probe, "probe").await.unwrap();
        rt::time::sleep(200).await;
        if !connection.connected() {
            connection.request_raw("proc.list", json!({}), defaults()).await.unwrap();
        }
    }
}

/// orq-agent ↔ hub › fs.watch emits debounced fs.change events (recursive, ignore)
#[rt::test]
async fn fs_watch_emits_changes() {
    let Some(world) = World::new().await else { return };
    let dir = world.in_work("watched");
    let at = |relative: &str| rt::path::join(&[&dir, relative]);
    mkdir(&at("sub")).await;
    mkdir(&at("node_modules")).await;
    let target = at("sub/f.txt");
    let (_, seen) = changes_of(&*world.connection, "w1", &target);
    let watch = BoxFsWatchParams { watch_id: "w1".into(), path: dir.clone(), recursive: true, ignore: Some(vec!["node_modules".into()]) };
    world.connection.request(box_methods::FsWatch, watch, defaults()).await.unwrap();
    until_watching(&*world.connection, "w1", &at("sub/probe")).await;
    rt::fs::write_file(&at("node_modules/x.js"), "ignored").await.unwrap();
    until_watching(&*world.connection, "w1", &target).await;
    let wrote = |change: &BoxFsChange| change.path == target && matches!(change.r#type, BoxFsChangeType::Create | BoxFsChangeType::Update);
    assert!(seen.borrow().iter().any(wrote), "{:?}", seen.borrow());
    assert!(!seen.borrow().iter().any(|change| change.path.contains("node_modules")));
    world.connection.request(box_methods::FsUnwatch, BoxFsUnwatchParams { watch_id: "w1".into() }, defaults()).await.unwrap();
    world.close().await;
}

/// orq-agent ↔ hub › file write/read: atomic, mkdirs, large with flow control, ranges, failures
#[rt::test]
async fn files_are_written_and_read() {
    let Some(world) = World::new().await else { return };
    let connection = &world.connection;
    let whole = async |path: &str, options: BoxReadFileOptions| connection.read_file(path, options).await.unwrap().collect_bytes().await.unwrap();
    let small = world.in_work("files/deep/hello.txt");
    connection.write_file(&small, "hello".into(), BoxWriteFileOptions { mkdirs: Some(true), mode: Some(0o640) }).await.unwrap();
    assert_eq!(read(&small).await, "hello");
    assert_eq!(permissions(&small).await, 0o640);
    assert_eq!(whole(&small, BoxReadFileOptions::default()).await, b"hello");

    let big = rt::crypto::random_bytes(3 * 1024 * 1024 + 17);
    let big_path = world.in_work("files/big.bin");
    let source = PassThrough::new();
    let (writer, path, readable) = (connection.clone(), big_path.clone(), source.as_readable().clone());
    let writing = rt::spawn(async move { writer.write_file(&path, readable.into(), BoxWriteFileOptions::default()).await });
    for chunk in big.chunks(100_000) {
        source.write(chunk);
    }
    source.end();
    writing.await.unwrap();
    assert!(rt::fs::read_file(&big_path).await.unwrap() == big);
    assert!(whole(&big_path, BoxReadFileOptions::default()).await == big);
    let range = BoxReadFileOptions { offset: Some(1000), length: Some(50), signal: None };
    assert_eq!(whole(&big_path, range).await, big[1000..1050]);

    let under_a_file = rt::path::join(&[&small, "under-a-file"]);
    assert_code(connection.write_file(&under_a_file, "x".into(), BoxWriteFileOptions::default()).await, &["ENOTDIR", "ENOENT"]);
    assert_code(connection.read_file(&world.in_work("files/missing"), BoxReadFileOptions::default()).await, &["ENOENT"]);
    world.close().await;
}

/// orq-agent ↔ hub › tar both ways
#[rt::test]
async fn tar_both_ways() {
    let Some(world) = World::new().await else { return };
    let connection = &world.connection;
    let source = world.root.join("tar-src");
    world.root.write("tar-src/proj/src/a.txt", "A");
    world.root.write("tar-src/proj/skip.log", "L");
    rt::fs::symlink("src/a.txt", &world.root.join("tar-src/proj/link")).await.unwrap();
    connection.write_tar(&world.in_work("untarred"), tar_of("-cf", &source), BoxWriteTarOptions::default()).await.unwrap();
    assert_eq!(read(&world.in_work("untarred/proj/src/a.txt")).await, "A");
    assert_eq!(rt::fs::readlink(&world.in_work("untarred/proj/link")).await.unwrap(), "src/a.txt");

    let stream = connection.read_tar(&world.in_work("untarred/proj"), BoxReadTarOptions { exclude: Some(vec!["*.log".into()]) }).await.unwrap();
    let out = world.root.join("tar-out");
    mkdir(&out).await;
    let options = SpawnOptions { stdio: vec![Stdio::Pipe, Stdio::Ignore, Stdio::Ignore].into(), ..Default::default() };
    let extract = spawn("tar", &["-xf", "-", "-C", &out], options).unwrap();
    stream.pipe(&extract.stdin());
    extract.exited().await.unwrap();
    assert_eq!(read(&world.root.join("tar-out/proj/src/a.txt")).await, "A");
    assert_code(rt::fs::stat(&world.root.join("tar-out/proj/skip.log")).await, &["ENOENT"]);

    assert_code(connection.read_tar(&world.in_work("no-such-dir"), BoxReadTarOptions::default()).await, &["ENOENT"]);

    // Gzipped: inflated by orq-agent before tar reads it; modes kept; a cut stream fails.
    let gzip = || BoxWriteTarOptions { compression: Some(BoxTarCompression::Gzip) };
    let script = world.root.write("tar-src/proj/src/run.sh", "#!/bin/sh\n");
    rt::fs::chmod(&script, 0o755).await.unwrap();
    connection.write_tar(&world.in_work("ungzipped"), tar_of("-czf", &source), gzip()).await.unwrap();
    assert_eq!(read(&world.in_work("ungzipped/proj/src/a.txt")).await, "A");
    assert_eq!(permissions(&world.in_work("ungzipped/proj/src/run.sh")).await, 0o755);
    let whole = tar_of("-czf", &source).collect_bytes().await.unwrap();
    let cut = PassThrough::new();
    cut.end_with(&whole[..whole.len() - 12]);
    assert!(connection.write_tar(&world.in_work("cut"), cut.as_readable().clone(), gzip()).await.is_err());
    world.close().await;
}

/// orq-agent ↔ hub › tcp: host → box, box port on host, and forward.listen to a host target
#[rt::test]
async fn tcp_both_ways() {
    let Some(world) = World::new().await else { return };
    let connection = &world.connection;
    let echo = world.echo.port();
    let tcp = connection.open_tcp(echo, None).await.unwrap();
    tcp.end_with("ping");
    assert_eq!(tcp.collect_text().await.unwrap(), "ping");
    let refused = HeldPort::new().await;
    assert_code(connection.open_tcp(refused.port, None).await, &["ECONNREFUSED"]);

    let forward = connection.forward_to_host(echo, BoxForwardToHostOptions::default()).await.unwrap();
    assert_eq!(round_trip(forward.host_port(), "via host port").await.unwrap(), "via host port");
    forward.close().await.unwrap();

    world.hub.handle_channel(BoxChannelKind::HostTcp, to_echo(echo));
    let listened = HeldPort::new().await;
    let box_port = listened.port;
    connection.request(box_methods::ForwardListen, BoxForwardSpec { box_port, target: "echo".into() }, defaults()).await.unwrap();
    assert_eq!(round_trip(box_port, "box to host").await.unwrap(), "box to host");
    connection.request(box_methods::ForwardUnlisten, BoxForwardUnlistenParams { box_port }, defaults()).await.unwrap();
    world.close().await;
}

/// orq-agent ↔ hub › setForwards: the box listens on the list's ports, or says why not (a taken port: EADDRINUSE)
#[rt::test]
async fn set_forwards_listens_or_says_why_not() {
    let Some(world) = World::new().await else { return };
    let echo = world.echo.port();
    world.hub.handle_channel(BoxChannelKind::HostTcp, to_echo(echo));
    let held = HeldPort::new().await;
    let box_port = held.port;
    assert_eq!(outcomes(&world.set_forwards(&[(box_port, "echo")], false).await), [(box_port, None)]);
    assert_eq!(round_trip(box_port, "via the list").await.unwrap(), "via the list");
    // A port the box already listens on, listened again (a reconnect's check): ok, and it keeps serving.
    assert_eq!(outcomes(&world.set_forwards(&[(box_port, "echo")], true).await), [(box_port, None)]);
    assert_eq!(round_trip(box_port, "listened again").await.unwrap(), "listened again");
    let taken = world.set_forwards(&[(box_port, "echo"), (echo, "echo")], false).await;
    assert_eq!(outcomes(&taken), [(echo, Some("EADDRINUSE".to_owned()))]);
    world.set_forwards(&[], false).await;
    assert_code(round_trip(box_port, "gone").await, &["ECONNREFUSED"]);
    world.close().await;
}

/// orq-agent ↔ hub › ssh-agent and mcp-bridge channels reach the host handlers
#[rt::test]
async fn ssh_agent_and_mcp_bridge_channels_reach_the_host() {
    let Some(world) = World::new().await else { return };
    world.hub.handle_channel(
        BoxChannelKind::SshAgent,
        Rc::new(|_, _, stream| {
            let answering = stream.clone();
            stream.once_data_fn(move |chunk| answering.end_with(format!("agent:{}", String::from_utf8_lossy(chunk))));
            Ok(())
        }),
    );
    let sock = run(world.exec("printenv", &["SSH_AUTH_SOCK"])).await.stdout.trim().to_owned();
    assert!(!sock.is_empty());
    let socket = create_connection(sock.as_str());
    let greeting = socket.clone();
    socket.once_connect(move || _ = greeting.write("hello"));
    let reply = socket.as_duplex().collect_text().await.unwrap();
    assert_eq!(reply, "agent:hello");

    world.hub.handle_channel(
        BoxChannelKind::McpBridge,
        Rc::new(|_, spec, stream| {
            let server_id = if let BoxChannelSpec::McpBridge { server_id, .. } = spec { server_id } else { "?".into() };
            let (answering, ending) = (stream.clone(), stream.clone());
            stream.on_data(move |chunk| _ = answering.write(format!("{server_id}:{}", String::from_utf8_lossy(chunk).to_uppercase())));
            stream.on_end(move || ending.end());
            Ok(())
        }),
    );
    let bridged = run_with(world.exec(&world.agent_path(), &["mcp-bridge", "srv1"]), Some("hello\n")).await.unwrap();
    assert_eq!(bridged.code, Some(0), "{bridged:?}");
    assert_eq!(bridged.stdout, "srv1:HELLO\n");
    world.close().await;
}

/// orq-agent ↔ hub › gh in the box: a config without a token whose requests reach GitHub through the host, until the login is withdrawn
#[rt::test]
async fn gh_in_the_box_reaches_github_through_the_host() {
    let Some(world) = World::new().await else { return };
    let seen: Rc<RefCell<Vec<Option<String>>>> = Rc::default();
    let authorizations = seen.clone();
    let github = rt::http::create_server(move |req, res| {
        authorizations.borrow_mut().push(req.header("authorization"));
        res.end_with(rt::json::stringify(&json!({ "login": "octocat", "path": req.url() })));
    });
    github.listen((0, "127.0.0.1")).await.unwrap();
    let origin = format!("http://127.0.0.1:{}", github.port());
    register_box_gh_api(
        &*world.hub,
        BoxGhApiDeps {
            workspace_account: Rc::new(|_| {
                Box::pin(async { Ok(Some(BoxGhAccount { provider: GitProviderId::Github, login: "octocat".into(), token: Some("ghp_host".into()) })) })
            }),
            origin: Some(Rc::new(move |_| origin.clone())),
            logger: None,
        },
    );
    let work = world.work.clone();
    let as_project = Box::new(move |record: &mut orq_config_3::config_pkg::StoredBox| {
        record.purpose = "project".into();
        record.project = Some(Some(StoredBoxProject { workspace: "acme".into(), name: "app".into(), path: work, ..Default::default() }));
        Ok(())
    });
    world.records.update(BOX_ID, as_project).await.unwrap();

    let dir = run(world.exec("printenv", &["GH_CONFIG_DIR"])).await.stdout.trim().to_owned();
    assert_eq!(dir, rt::path::join(&[&world.data_dir, "gh"]));
    let config = read(&rt::path::join(&[&dir, "config.yml"])).await;
    let hosts = read(&rt::path::join(&[&dir, "hosts.yml"])).await;
    assert!(re!(r#"^"github\.com":"#).test(&hosts), "{hosts}");
    assert!(hosts.contains(r#"user: "octocat""#), "{hosts}");
    assert!(!format!("{config}{hosts}").contains("ghp_host"));
    let socket_path = re!(r#"^http_unix_socket: "(.+)"$"#, "m").exec(&config).unwrap_or_else(|| panic!("{config}")).str(1).to_owned();

    // What gh does with that config: plain HTTP for api.github.com on the socket, with the token hosts.yml gave it.
    let headers = vec![("host", "api.github.com"), ("authorization", "token held-by-the-orquester-host"), ("connection", "close")];
    let req = rt::http::request(rt::http::RequestOptions {
        socket_path: Some(socket_path),
        path: Some("/user".into()),
        headers: headers.into(),
        ..Default::default()
    })
    .unwrap();
    req.end();
    let res = req.response().await.unwrap();
    assert_eq!(res.status_code(), 200);
    assert_eq!(rt::json::parse(&res.collect_text().await.unwrap()).unwrap(), json!({ "login": "octocat", "path": "/user" }));
    assert_eq!(*seen.borrow(), [Some("token ghp_host".to_owned())]);

    // The workspace lost its account: the next connect takes the config away again.
    world.gh_login.replace(None);
    let up = wait_reconnected(&*world.connection);
    world.proxy.cut_all();
    up.await;
    assert_eq!(run(world.exec("printenv", &["GH_CONFIG_DIR"])).await.code, Some(1));
    assert_code(rt::fs::stat(&dir).await, &["ENOENT"]);
    github.close().detach();
    world.close().await;
}

/// orq-agent ↔ hub › token, git-credential and rpc subcommands round-trip through the control socket
#[rt::test]
async fn subcommands_round_trip_through_the_control_socket() {
    let Some(world) = World::new().await else { return };
    world.hub.handle(
        box_methods::TokenGet,
        Rc::new(|context, params, _| {
            let extra = (params.agent == BoxTokenAgent::Codex).then(|| [("chatgptAccountId".to_owned(), "org-1".to_owned())].into());
            Box::pin(async move {
                Ok(BoxTokenGetResult {
                    access_token: format!("tok-{}-{}-{}", params.agent, params.account_id, context.box_id),
                    expires_at: Some(rt::time::now_ms() + 3_600_000),
                    extra,
                })
            })
        }),
    );
    world.hub.handle(
        box_methods::GitCredential,
        Rc::new(|_, params, _| {
            let known = params.operation == BoxGitCredentialOperation::Get && params.input.contains("host=github.com");
            let output = if known { "username=x-access-token\npassword=secret\n" } else { "" };
            Box::pin(async move { Ok(BoxGitCredentialResult { output: output.into() }) })
        }),
    );
    let agent = world.agent_path();
    let parsed = |ran: &Ran| rt::json::parse(&ran.stdout).unwrap_or_else(|_| panic!("{ran:?}"));

    let grok = run(world.exec(&agent, &["token", "grok", "--account", "acc-1"])).await;
    assert_eq!(grok.code, Some(0), "{}", grok.stderr);
    let answer = parsed(&grok);
    assert_eq!(answer["access_token"], format!("tok-grok-acc-1-{BOX_ID}"));
    let expires_in = answer["expires_in"].as_f64().unwrap();
    assert!(expires_in > 3500.0 && expires_in <= 3600.0, "{expires_in}");

    let codex = parsed(&run(world.exec(&agent, &["token", "codex", "--account", "acc-2"])).await);
    assert_eq!(codex["accessToken"], format!("tok-codex-acc-2-{BOX_ID}"));
    assert_eq!(codex["extra"], json!({ "chatgptAccountId": "org-1" }));

    let got = run_with(world.exec(&agent, &["git-credential", "get"]), Some("protocol=https\nhost=github.com\n\n")).await.unwrap();
    assert_eq!(got.stdout, "username=x-access-token\npassword=secret\n");
    let stored = run_with(world.exec(&agent, &["git-credential", "store"]), Some("protocol=https\n\n")).await.unwrap();
    assert_eq!((stored.code, stored.stdout.as_str()), (Some(0), ""));

    let unknown = run(world.exec(&agent, &["rpc", "nope.x", "{}"])).await;
    assert_eq!(unknown.code, Some(1));
    assert!(unknown.stderr.contains("UNKNOWN_METHOD"), "{unknown:?}");
    let status = run(world.exec(&agent, &["status"])).await;
    assert_eq!(parsed(&status), json!({ "connected": true, "boxId": BOX_ID, "version": "it-1" }));
    world.close().await;
}

/// orq-agent ↔ hub › the relay socket gives local processes the same BoxConnection
#[rt::test]
async fn the_relay_gives_the_same_connection() {
    let Some(world) = World::new().await else { return };
    let relay = world.relay().await;
    assert!(relay.connected());
    assert_eq!(relay.sys().data_dir, world.data_dir);
    let stat_work = BoxFsStatParams { path: world.work.clone(), follow_symlinks: None };
    let kind = relay.request(box_methods::FsStat, stat_work.clone(), defaults()).await.unwrap().map(|stat| stat.kind);
    assert_eq!(kind, Some(BoxFsKind::Dir));
    let echoed = run_with(relay.exec(exec_options("cat", &[])), Some("through the relay")).await.unwrap();
    assert_eq!(echoed.stdout, "through the relay");
    let content = rt::crypto::random_bytes(600_000);
    let file = world.in_work("relay.bin");
    relay.write_file(&file, content.clone().into(), BoxWriteFileOptions::default()).await.unwrap();
    assert!(relay.read_file(&file, BoxReadFileOptions::default()).await.unwrap().collect_bytes().await.unwrap() == content);

    let dir = world.in_work("relay-watch");
    mkdir(&dir).await;
    let probe = rt::path::join(&[&dir, "x"]);
    let watch = BoxFsWatchParams { watch_id: "rw".into(), path: dir, recursive: true, ignore: None };
    relay.request(box_methods::FsWatch, watch, defaults()).await.unwrap();
    until_watching(&*relay, "rw", &probe).await;

    // A dropped box link shows on the relay, and requests wait for the reconnect.
    let (down, up) = (wait_status(&*relay, false), wait_status(&*relay, true));
    world.proxy.cut_all();
    down.await;
    let asking = relay.clone();
    let waiting = rt::spawn(async move {
        let options = BoxRequestOptions { timeout_ms: Some(60_000), ..Default::default() };
        asking.request(box_methods::FsStat, stat_work, options).await
    });
    up.await;
    assert_eq!(waiting.await.unwrap().map(|stat| stat.kind), Some(BoxFsKind::Dir));
    relay.close();
    world.close().await;
}

/// A detached `sh -c script` in the box, as the agent host spawns its CLIs, and the notices it gives.
fn box_child(world: &World, relay: &Rc<dyn BoxRelayConnection>, script: &str, detach: Option<BoxDetachSpec>) -> (BoxProviderChild, Rc<RefCell<Vec<String>>>) {
    let notices: Rc<RefCell<Vec<String>>> = Rc::default();
    let heard = notices.clone();
    let child = spawn_box_child(SpawnBoxChildOptions {
        detach,
        on_notice: Some(Rc::new(move |message| heard.borrow_mut().push(message.to_owned()))),
        ..SpawnBoxChildOptions::new(relay.clone(), "sh", vec!["-c".into(), script.into()], &world.work)
    });
    (child, notices)
}
fn ended(child: &BoxProviderChild) -> impl Future<Output = (&'static str, Option<i64>, Option<String>)> + use<> {
    let exited = child.exited.clone();
    async move {
        let reason = exited.await;
        (reason.kind(), reason.code(), reason.signal().map(|signal| signal.to_string()))
    }
}

/// orq-agent ↔ hub › an agent child in the box keeps running across a dropped link and reattaches through the relay
#[rt::test]
async fn an_agent_child_reattaches_through_the_relay() {
    let Some(world) = World::new().await else { return };
    let relay = world.relay().await;
    let (child, notices) = box_child(&world, &relay, r#"echo one; read x; echo "two:$x""#, detached("rc-1", None));
    let first_line = wait_for_text(&child.stdout, "one\n");
    let out = gather(&child.stdout);
    first_line.await.unwrap();
    let up = wait_reconnected(&*relay);
    world.proxy.cut_all();
    up.await;
    child.stdin.write("x\n");
    assert_eq!(ended(&child).await, ("exit", Some(0), None), "{:?}", notices.borrow());
    assert_eq!(lossy(&out), "one\ntwo:x\n");
    assert!(notices.borrow().iter().any(|notice| notice.contains("reattached at offset 4")), "{:?}", notices.borrow());
    relay.close();
    world.close().await;
}

/// orq-agent ↔ hub › an agent child whose output the box dropped while it was away is ended, and its process killed
#[rt::test]
async fn an_agent_child_with_dropped_output_is_ended() {
    let Some(world) = World::new().await else { return };
    let (go, done) = (world.root.join("rc2-go"), world.root.join("rc2-done"));
    assert_eq!(spawn_sync("mkfifo", &[&go, &done], SpawnSyncOptions::default()).unwrap().status, Some(0));
    let relay = world.relay().await;
    // Waits for the test, writes four times its buffer, reports that locally, then idles.
    let script = format!("echo ready; read x < '{go}'; head -c 4096 /dev/zero; echo done > '{done}'; read y");
    let (child, notices) = box_child(&world, &relay, &script, detached("rc-2", Some(1024)));
    wait_for_text(&child.stdout, "ready\n").await.unwrap();
    // The box stays away while the process writes past its buffer.
    let down = wait_status(&*relay, false);
    let release = world.proxy.hold();
    world.proxy.cut_all();
    down.await;
    rt::fs::write_file(&go, "go\n").await.unwrap();
    assert_eq!(read(&done).await, "done\n");
    release();
    assert_eq!(ended(&child).await, ("signal", None, Some("SIGKILL".to_owned())), "{:?}", notices.borrow());
    assert!(notices.borrow().iter().any(|notice| notice.contains("dropped")), "{:?}", notices.borrow());
    let listed = world.connection.request(box_methods::ProcList, BoxNoParams {}, defaults()).await.unwrap();
    assert!(listed.iter().all(|listed| listed.proc_id != "rc-2" || !listed.running), "the process in the box was killed");
    relay.close();
    world.close().await;
}

/// orq-agent ↔ hub › an agent child whose orq-agent was stopped (an OOM-failed unit) ends as lost, never as a clean exit
#[rt::test]
async fn an_agent_child_whose_orq_agent_stopped_is_lost() {
    let Some(world) = World::new().await else { return };
    let relay = world.relay().await;
    // Like `codex app-server`: reads its stdin until EOF, then exits 0.
    let (child, notices) = box_child(&world, &relay, "echo ready; cat > /dev/null; echo eof", detached("rc-3", None));
    let err = gather(&child.stderr);
    wait_for_text(&child.stdout, "ready\n").await.unwrap();
    let down = wait_status(&*relay, false);
    // systemd stops a unit whose process was OOM-killed with SIGTERM to orq-agent alone (KillMode=process).
    let stopped = world.agent.borrow().child.clone();
    stopped.kill(SIGTERM);
    stopped.exited().await.unwrap();
    down.await;
    let url = format!("http://127.0.0.1:{}", world.proxy.port);
    world.agent.replace(Agent::start(&world.built.path(), &[("ORQ_DAEMON_URL", &url), ("ORQ_DATA_DIR", &world.data_dir)]));
    // Its stdin ended with orq-agent, so it exited 0 unseen: the box can only say it was lost.
    let (kind, code, signal) = ended(&child).await;
    assert_eq!((kind, code), ("signal", None), "{:?}", notices.borrow());
    // Recovery may catch it still exiting after EOF and stop it, or find it already gone.
    assert!(matches!(signal.as_deref(), Some("SIGHUP" | "SIGTERM")), "{signal:?}");
    assert!(re!(r"^\[orquester\] .+", "m").test(&lossy(&err)), "{}", lossy(&err));
    relay.close();
    world.close().await;
}

/// orq-agent ↔ hub › agent.shutdown ends orq-agent for good
#[rt::test]
async fn agent_shutdown_ends_orq_agent() {
    let Some(world) = World::new().await else { return };
    let lost = wait_status(&*world.connection, false);
    let over = BoxAgentShutdownParams { reason: "test over".into(), uninstall: None };
    world.connection.request(box_methods::AgentShutdown, over, defaults()).await.unwrap();
    let child = world.agent.borrow().child.clone();
    assert_eq!(child.exited().await.unwrap().code, Some(0), "{}", world.agent.borrow().logs());
    lost.await;
    world.close().await;
}

/// orq-agent version handshake › an outdated agent downloads the current build, verifies it, replaces itself and reconnects
#[rt::test]
async fn an_outdated_agent_replaces_itself() {
    let root = temp_dir("orq-up-");
    let (old_bin, new_bin) = (root.join("bin/orq-agent"), root.join("builds/orq-agent"));
    mkdir(&root.join("bin")).await;
    mkdir(&root.join("builds")).await;
    if !build_test_agent(&old_bin, "it-old").await.unwrap() {
        eprintln!("Go toolchain not installed");
        return;
    }
    build_test_agent(&new_bin, "it-new").await.unwrap();
    let bytes = rt::fs::read_file(&new_bin).await.unwrap();
    let build = BoxAgentBuild {
        platform: String::new(),
        version: "it-new".into(),
        path: new_bin,
        sha256: rt::crypto::sha256_hex(&bytes),
        size: bytes.len().try_into().unwrap(),
    };
    let records = MemoryRecords::new();
    records.add("box-up-000001", |_| {});
    let hub = create_box_hub(BoxHubDeps { relay: Some(false), ..hub_deps(&root, &records, Builds { version: "it-new", build: Some(build) }) });
    let server = start_hub_server(hub.clone()).await.unwrap();
    let token_file = root.write("token", hub.issue_bootstrap_token("box-up-000001", 60_000).await.unwrap());
    rt::fs::chmod(&token_file, 0o600).await.unwrap();
    let own = [("ORQ_DAEMON_URL", server.url.as_str()), ("ORQ_BOOTSTRAP_TOKEN_FILE", &token_file), ("ORQ_DATA_DIR", &root.join("data"))];
    let agent = Agent::start(&old_bin, &own);
    let connection = hub.wait_connected("box-up-000001", connect_timeout()).await.unwrap_or_else(|error| panic!("{error:?}\n{}", agent.logs()));
    assert_eq!(connection.agent_version(), "it-new", "{}", agent.logs());
    assert!(rt::fs::read_file(&old_bin).await.unwrap() == bytes, "the executable was replaced in place");
    assert!(agent.child.is_running(), "re-exec keeps the same process");
    let done = BoxAgentShutdownParams { reason: "done".into(), uninstall: None };
    connection.request(box_methods::AgentShutdown, done, defaults()).await.unwrap();
    assert_eq!(agent.exited().await, Some(0));
    hub.close().await;
    server.app.close().await.unwrap();
}
