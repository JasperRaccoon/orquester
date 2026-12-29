//! Port of apps/daemon/src/agent-host/host-teardown.test.ts
//!
//! The host's teardown and intentional-stop handover through the real composition root.
//!
//! Every deploy's drain-restart, a manual host restart and a SIGTERM run `AgentHost::stop`: the shutdown abort fires each adapter's own abort listener,
//! which starts its `stop_all`, and `stop` then awaits `stop_all` itself, lets the consumers read what the teardown queued, and only then stops the
//! orchestrator. Only a test through `stop` sees what the teardown finishes before the process exits: an adapter-level test calls `stop_all` once, with
//! nothing racing it and nobody consuming its stream.
//!
//! The provider CLIs on the host's PATH are the committed mocks, behind shims in the temp HOME's `.local/bin` (`host_session_path` puts it on the session
//! PATH); `PATH=/usr/bin:/bin` resolves no other adapter's CLI. Linux-only where the leftover sweep reads `/proc`, as those assertions do.
use crate::support::{mkdirs, read_json, write_executable};
use orq_adapter_codex_7::agent_host::adapters::codex::testing::{MockCodexServer, MockConfig, MockTurnScript, write_mock_codex_server};
use orq_agent_chat_2::agent_chat::host_client::{AgentHostClient, AgentHostClientOptions, HostClient, HostJsonInit};
use orq_agent_host_2::agent_host::main::{AgentHost, StartAgentHostOptions, start_agent_host};
use orq_agent_host_boxes_1::agent_host::adapter_testing::Quiet;
use orq_agent_host_orchestration_4::agent_host::orchestration::orchestrator::ThreadSubscription;
use orq_agent_host_support_1::agent_host::host_protocol::{
    CreateHostThreadRequest, HostThreadCreateFields, SessionToolsManifest, agent_host_routes, daemon_routes_for_host,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AccountHomeKind, AgentChatCommandName};
use orq_config_3::config_pkg::{agent_chat_thread_events_path, agent_chat_thread_meta_path, agent_host_socket_path, agent_host_token_path};
use rt::crypto::random_uuid;
use rt::fs::{RmOptions, sync};
use rt::http::{Server, create_server};
use rt::path::join;
use rt::process::{SIGKILL, kill, node_path};
use rt::testing::{TempDir, fixture_path, temp_dir};
use rt::{Deferred, Env, Promise, json};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

fn grok_mock() -> String {
    fixture_path("agent-host/adapters/grok/testing/mock-grok.mjs")
}

fn proc_file(pid: i64, file: &str) -> Option<String> {
    sync::read_file(&format!("/proc/{pid}/{file}")).ok().map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}
/// Whether `pid` still runs (a zombie is gone).
fn running(pid: i64) -> bool {
    let state = proc_file(pid, "stat").and_then(|stat| stat[stat.rfind(')')? + 2..].chars().next());
    state.is_some_and(|state| state != 'Z' && state != 'X')
}
/// Every live process whose environment carries `entry` exactly, with its argv; none where there is no `/proc`.
fn processes_with(entry: &str) -> Vec<(i64, Vec<String>)> {
    let pids = sync::readdir("/proc").unwrap_or_default().into_iter().filter_map(|name| name.parse::<i64>().ok());
    pids.filter(|pid| *pid > 1 && *pid != rt::process::pid())
        .filter(|pid| proc_file(*pid, "environ").is_some_and(|environ| environ.split('\0').any(|it| it == entry)) && running(*pid))
        .map(|pid| {
            let cmdline = proc_file(pid, "cmdline").unwrap_or_default();
            (pid, cmdline.split('\0').filter(|arg| !arg.is_empty()).map(str::to_owned).collect())
        })
        .collect()
}

/// What the Grok mock's `leftover` scenario started, by role.
#[derive(Debug, Default)]
struct Launched {
    helper: Vec<i64>,
    shell: Vec<i64>,
    member: Vec<i64>,
    daemon: Vec<i64>,
}
/// …under `mark`.
fn launched(mark: &str) -> Launched {
    let mut found = Launched::default();
    for (pid, argv) in processes_with(&format!("GROK_RIG_MARK={mark}")) {
        match argv.join(" ").as_str() {
            "sleep 301" => found.helper.push(pid),
            "sleep 302" => found.member.push(pid),
            "sleep 303" => found.daemon.push(pid),
            line if argv[0] == "sh" && line.contains("sleep 302 &") => found.shell.push(pid),
            _ => {}
        }
    }
    found
}

/// Kills whatever carries its `NAME=value` when dropped, so nothing a test started outlives the suite.
struct Reaper(String);
impl Drop for Reaper {
    fn drop(&mut self) {
        for (pid, _) in processes_with(&self.0) {
            let _ = kill(pid, SIGKILL);
        }
    }
}

/// A mock Codex server's temp dir, removed when dropped.
struct CodexMock(MockCodexServer);
impl CodexMock {
    fn new(config: MockConfig) -> Self {
        CodexMock(write_mock_codex_server(config).unwrap())
    }
}
impl Drop for CodexMock {
    fn drop(&mut self) {
        let _ = sync::rm(&self.0.dir, RmOptions::RECURSIVE_FORCE);
    }
}

/// Resolves once the thread has persisted an event `matches` accepts. It subscribes at the call.
fn persisted(host: &AgentHost, thread_id: &str, matches: impl Fn(&Value) -> bool + 'static) -> Promise<()> {
    let found = Deferred::new();
    let seen = found.clone();
    let subscribing = host.orchestrator.subscribe(
        thread_id,
        ThreadSubscription::new(Rc::new(move |events| {
            if events.iter().any(|event| matches(&json::to_value(&**event))) {
                seen.resolve(());
            }
        })),
    );
    rt::spawn(async move {
        let subscription = subscribing.await.unwrap();
        found.promise().await;
        subscription.off();
    })
}

fn read_log(appdir: &str, thread_id: &str) -> Vec<Value> {
    let text = sync::read_file_to_string(&agent_chat_thread_events_path(appdir, thread_id)).unwrap();
    text.split('\n').filter(|line| !line.trim().is_empty()).map(|line| json::parse(line).unwrap()).collect()
}

/// The activities of `kind` the log holds.
fn activities_of(log: &[Value], kind: &str) -> Vec<Value> {
    let appended = log.iter().filter(|event| event["type"] == "thread.activity-appended").map(|event| &event["payload"]["activity"]);
    appended.filter(|activity| activity["activityKind"] == kind).cloned().collect()
}
/// The payload of every `thread.session-set`.
fn session_sets(log: &[Value]) -> Vec<&Value> {
    log.iter().filter(|event| event["type"] == "thread.session-set").map(|event| &event["payload"]).collect()
}

struct Rig {
    thread_id: String,
    root: TempDir,
    appdir: String,
    project: String,
    /// The host's environment: a second host on the same appdir starts with it.
    env: Env,
    host: Rc<AgentHost>,
    stopped: Promise<()>,
    /// Answers manifests while the rig lives: nobody serves a connection to a server whose last handle is gone.
    _daemon: Server,
}

/// Point the shim `name` of the rig's PATH at `script`, run under this node.
fn write_shim(home: &str, name: &str, script: &str) {
    write_executable(&join(&[home, ".local", "bin", name]), &format!("#!/bin/sh\nexec {} {script} \"$@\"\n", node_path()));
}

async fn start_host(appdir: &str, env: &Env, on_stopped: Option<Rc<dyn Fn()>>) -> Rc<AgentHost> {
    let options = StartAgentHostOptions {
        appdir: Some(appdir.to_owned()),
        env: Some(env.clone()),
        logger: Some(Rc::new(Quiet)),
        on_stopped,
        ..Default::default()
    };
    let host = start_agent_host(options).await.unwrap();
    if let Err(error) = host.ready.clone().await {
        host.stop().await.unwrap();
        panic!("the host did not open: {error:?}");
    }
    host
}

async fn stop_through_http(rig: &Rig, marked_thread_ids: &[&str]) {
    let token = sync::read_file_to_string(&agent_host_token_path(&rig.appdir, 0)).unwrap().trim().to_owned();
    let client = AgentHostClient::new(AgentHostClientOptions {
        socket_path: agent_host_socket_path(&rig.appdir, "linux", 0),
        token: Rc::new(move || Some(token.clone())),
    });
    let response = client.json("POST", agent_host_routes::STOP, None, HostJsonInit::default()).await.unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.value, Some(json!({ "ok": true, "markedThreadIds": marked_thread_ids })));
    rig.stopped.clone().await;
}

/// The daemon's half a provider session needs at its start: the session-tool manifest route (`daemon_routes_for_host::SESSION_TOOLS_MANIFEST`), answering
/// every thread with no tools and no MCP denials. Without a daemon the host knows no denials and refuses to start a session.
async fn serve_daemon_manifests(socket_path: &str) -> Server {
    let manifest = json::stringify(&SessionToolsManifest::default());
    let server = create_server(move |request, response| {
        request.resume();
        let known = request.method() == "POST" && request.url() == daemon_routes_for_host::SESSION_TOOLS_MANIFEST;
        let (status, body) = if known { (200, manifest.clone()) } else { (404, json::stringify(&json!({ "code": "THREAD_NOT_FOUND" }))) };
        let response = response.clone();
        request.on_end(move || {
            response.write_head(status, [("content-type", "application/json")]).unwrap().end_with(body.as_str());
        });
    });
    server.listen(socket_path).await.unwrap();
    server
}

/// A host on a temp appdir whose PATH resolves exactly `shim` (its name → the script it runs under this node) and a daemon socket that answers manifests.
async fn boot_host(shim: (&str, &str), extra_env: &[(&str, &str)]) -> Rig {
    let root = temp_dir("host-teardown-");
    let (appdir, home, project) = (root.join("appdir"), root.join("home"), root.join("project"));
    let tmp = join(&[&appdir, "tmp"]);
    for dir in [&join(&[&home, ".local", "bin"]), &project, &tmp] {
        mkdirs(dir);
    }
    write_shim(&home, shim.0, shim.1);
    let daemon_socket = root.join("daemon.sock");
    let daemon = serve_daemon_manifests(&daemon_socket).await;
    let base = [
        ("HOME", home.as_str()),
        ("PATH", "/usr/bin:/bin"),
        ("ORQUESTER_APPDIR", &appdir),
        ("TMPDIR", &tmp),
        ("ORQUESTER_DAEMON_SOCK", &daemon_socket),
    ];
    let env: Env = base.iter().chain(extra_env).map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect();
    let stopped = Deferred::new();
    let on_stopped = stopped.clone();
    let on_stopped: Rc<dyn Fn()> = Rc::new(move || {
        on_stopped.resolve(());
    });
    let host = start_host(&appdir, &env, Some(on_stopped)).await;
    Rig { thread_id: random_uuid(), root, appdir, project, env, host, stopped: stopped.promise(), _daemon: daemon }
}

impl Rig {
    async fn create_thread(&self, title: &str, ref_id: &str, model: &str, launch_env: &[(&str, &str)]) {
        let launch_env = launch_env.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect();
        let fields = HostThreadCreateFields {
            thread_id: self.thread_id.clone(),
            project_path: self.project.clone(),
            cwd: self.project.clone(),
            title: title.to_owned(),
            ref_id: ref_id.to_owned(),
            home: Some(AccountHomeKind::System),
            model_selection: Some(json!({ "model": model })),
            runtime_mode: Some("approval-required".into()),
            launch_env: Some(launch_env),
            ..Default::default()
        };
        self.host.orchestrator.create_thread(CreateHostThreadRequest { fields, ..Default::default() }).await.unwrap();
    }
    async fn turn(&self, input: &str) {
        let body = json!({ "commandId": random_uuid(), "input": input, "interactionMode": "default" });
        self.host.orchestrator.command(&self.thread_id, AgentChatCommandName::Turn, body).await.unwrap();
    }
    fn log(&self) -> Vec<Value> {
        read_log(&self.appdir, &self.thread_id)
    }
    /// The thread's `meta.json`.
    fn meta(&self) -> Value {
        read_json(&agent_chat_thread_meta_path(&self.appdir, &self.thread_id))
    }
}

/// Start a Grok thread whose turn leaves the mock's `leftover` work running, and settle it.
async fn grok_turn_with_leftovers(rig: &Rig, launch_env: &[(&str, &str)]) {
    let launch_env: Vec<_> = [("GROK_MOCK_SCENARIO", "leftover")].iter().chain(launch_env).copied().collect();
    rig.create_thread("teardown", "grok", "grok-4.6", &launch_env).await;
    // The mock's turn starts a helper at the session's open, a shell with a member and a daemonizing grandchild, then reports the shell and ends.
    let settled = persisted(&rig.host, &rig.thread_id, |event| {
        let payload = &event["payload"];
        event["type"] == "thread.session-set"
            && payload["session"]["status"] == "ready"
            && payload["session"]["activeTurnId"].is_null()
            && payload.get("turn").is_some()
    });
    rig.turn("go").await;
    settled.await;
}

#[cfg(target_os = "linux")]
mod teardown {
    use super::*;
    use orq_adapter_codex_7::agent_host::adapters::codex::testing::MockSpawnChildTurn;
    use orq_config_3::config_pkg::agent_chat_thread_leftover_work_path;

    /// a host teardown waits for every Grok session's stop: its helpers swept, the left-running row and the stop in the log, its work left running
    #[rt::test]
    async fn waits_for_every_grok_sessions_stop() {
        let mark = random_uuid();
        let _reaper = Reaper(format!("GROK_RIG_MARK={mark}"));
        let rig = boot_host(("grok", &grok_mock()), &[]).await;
        grok_turn_with_leftovers(&rig, &[("GROK_RIG_MARK", &mark)]).await;
        let before = launched(&mark);
        assert_eq!(before.helper.len(), 1, "the helper runs");
        assert_eq!(before.shell.len(), 1, "and so does the shell the turn left");

        // What production does at a deploy, a host restart or a SIGTERM, and then exits the moment it resolves.
        rig.host.stop().await.unwrap();

        let after = launched(&mark);
        assert!(after.helper.is_empty(), "the session's helper is swept before the teardown resolves");
        assert_eq!(after.shell, before.shell, "a deploy never kills running work");
        assert_eq!(after.member, before.member);
        assert_eq!(after.daemon, before.daemon, "nor what daemonized away");

        let log = rig.log();
        let closing: Vec<Value> = activities_of(&log, "task.completed")
            .iter()
            .map(|activity| &activity["payload"])
            .filter(|payload| payload["taskId"] == "task-bg-1")
            .map(|payload| json!([payload["status"], payload["leftRunning"]]))
            .collect();
        assert_eq!(closing, [json!(["stopped", true])], "the shell's closing row reaches the log, saying where to stop it");
        let warnings = activities_of(&log, "runtime.warning");
        let ended = warnings.iter().filter(|activity| activity["summary"].as_str().unwrap().starts_with("Background work stopped"));
        assert_eq!(ended.count(), 0, "nothing says that the shell ended");
        assert_eq!(session_sets(&log).last().unwrap()["session"]["status"], "stopped", "and so does the session's own stop");
        let remembered = read_json(&agent_chat_thread_leftover_work_path(&rig.appdir, &rig.thread_id));
        assert_eq!(remembered["launches"].as_array().unwrap().len(), 1, "the work it left running is remembered for the user's end");
        rig.host.stop().await.unwrap();
    }

    /// an authenticated host stop reaps a helper that ignores SIGTERM before reporting completion
    #[rt::test]
    async fn an_authenticated_stop_reaps_a_helper_that_ignores_sigterm() {
        let mark = random_uuid();
        let _reaper = Reaper(format!("GROK_RIG_MARK={mark}"));
        let rig = boot_host(("grok", &grok_mock()), &[]).await;
        grok_turn_with_leftovers(&rig, &[("GROK_RIG_MARK", &mark), ("GROK_MOCK_HELPER_IGNORES_TERM", "1")]).await;
        assert_eq!(launched(&mark).helper.len(), 1, "the helper runs");

        // Grok's lifecycle test owns the exact TERM-to-KILL grace. Here the host's completion callback must wait for the real helper to be gone.
        stop_through_http(&rig, &[]).await;
        assert!(launched(&mark).helper.is_empty(), "only the SIGKILL ends it, and it came");
        rig.host.stop().await.unwrap();
    }

    /// a host teardown waits for every Codex session's stop: the turn's settle, a live agent's stop and the session's in the log, the child gone
    #[rt::test]
    async fn waits_for_every_codex_sessions_stop() {
        // A turn that keeps running with a live collab child: what a deploy finds.
        let script = MockSpawnChildTurn { child_thread_id: "child-1".to_owned(), keep_parent_running: Some(true) };
        let server = CodexMock::new(MockConfig::turns([MockTurnScript::SpawnChild(script)]));
        let rig = boot_host(("codex", &server.0.bin), &[]).await;
        let marker = format!("ORQUESTER_SESSION_ID={}", rig.thread_id);
        let _reaper = Reaper(marker.clone());
        rig.create_thread("teardown", "codex", "gpt-5.5", &[]).await;
        let started = persisted(&rig.host, &rig.thread_id, |event| {
            event["type"] == "thread.activity-appended" && event["payload"]["activity"]["activityKind"] == "task.started"
        });
        rig.turn("go").await;
        started.await;
        let child = || -> Vec<i64> {
            processes_with(&marker).into_iter().filter(|(_, argv)| argv.contains(&server.0.bin)).map(|(pid, _)| pid).collect()
        };
        assert_eq!(child().len(), 1, "the session's app-server runs");

        rig.host.stop().await.unwrap();

        assert!(child().is_empty(), "the app-server is gone before the teardown resolves");
        let log = rig.log();
        let sets = session_sets(&log);
        assert_eq!(sets.last().unwrap()["session"]["status"], "stopped", "the session's stop reaches the log");
        assert!(sets.iter().any(|payload| payload["turn"]["turnId"] == "thread-mock-1-turn-1"), "so does the running turn's settle");
        let ended: Vec<Value> = activities_of(&log, "task.completed")
            .iter()
            .map(|activity| json!([activity["payload"]["taskId"], activity["payload"]["status"]]))
            .collect();
        assert_eq!(ended, [json!(["child-1", "stopped"])], "and the live agent's stop");
        rig.host.stop().await.unwrap();
    }
}

// the intentional-stop handover, through two real hosts on one appdir

/// Resolves with the thread's log once `holds` is true of it: read off disk, once the subscription is armed and again after every event the host appends.
fn until_log(host: &AgentHost, appdir: &str, thread_id: &str, holds: impl Fn(&[Value]) -> bool + 'static) -> Promise<Vec<Value>> {
    let appended: Rc<RefCell<Deferred<()>>> = Rc::new(RefCell::new(Deferred::new()));
    let signal = appended.clone();
    let subscribing = host.orchestrator.subscribe(
        thread_id,
        ThreadSubscription::new(Rc::new(move |_| {
            signal.borrow().resolve(());
        })),
    );
    let (appdir, thread_id) = (appdir.to_owned(), thread_id.to_owned());
    rt::spawn(async move {
        let subscription = subscribing.await.unwrap();
        loop {
            let next = Deferred::new();
            appended.replace(next.clone());
            let log = read_log(&appdir, &thread_id);
            if holds(&log) {
                subscription.off();
                return log;
            }
            next.promise().await;
        }
    })
}

/// The turn the log's latest session block says is running.
fn running_turn(log: &[Value]) -> Option<String> {
    let sets = session_sets(log);
    let last = &sets.last()?["session"];
    last["activeTurnId"].as_str().filter(|_| last["status"] == "running").map(str::to_owned)
}

/// A deploy's handover: `/stop` marks the running turn, the host's teardown writes what it did to it (the turn interrupted, the session stopped),
/// and the next host on the same appdir continues it, for every adapter, now that every adapter's teardown rows reach the log. Answers the first host's
/// turn, the log and the next host.
async fn handover(rig: &Rig, ref_id: &str, model: &str, launch_env: &[(&str, &str)], before_next_host: impl FnOnce()) -> (String, Vec<Value>, Rc<AgentHost>) {
    rig.create_thread("handover", ref_id, model, launch_env).await;
    let running = until_log(&rig.host, &rig.appdir, &rig.thread_id, |log| running_turn(log).is_some());
    rig.turn("a long job").await;
    let first = running_turn(&running.await).unwrap();
    stop_through_http(rig, &[&rig.thread_id]).await;

    let stopped = rig.meta();
    assert_eq!(stopped["session"]["status"], "stopped", "the teardown's rows reached the log");
    assert_eq!(stopped["session"]["activeTurnId"], Value::Null);
    // Stamped: only a marker this code wrote may continue a turn the teardown settled. The next host reads it back through the store's schema.
    assert_eq!(stopped["continueAfterRestart"]["turnId"], first.as_str());
    assert!(stopped["continueAfterRestart"]["markedAt"].is_string(), "the marker is stamped");

    before_next_host();
    let next = start_host(&rig.appdir, &rig.env, None).await;
    let old = first.clone();
    let log = until_log(&next, &rig.appdir, &rig.thread_id, move |log| running_turn(log).is_some_and(|turn| turn != old)).await;
    // The continuation's effect clears the marker once the turn runs.
    next.orchestrator.drain().await.unwrap();
    (first, log, next)
}

/// What the handover must leave: the old turn settled once, by the teardown; no error; no marker.
fn assert_continued(rig: &Rig, first: &str, log: &[Value]) {
    assert_eq!(rig.meta().get("continueAfterRestart"), None, "the marker is cleared");
    let settled = session_sets(log).iter().filter(|payload| payload["turn"]["turnId"] == first).count();
    assert_eq!(settled, 1, "the old turn is settled once, by the teardown");
    let errors: Vec<Value> = activities_of(log, "runtime.error").iter().map(|activity| activity["summary"].clone()).collect();
    assert!(errors.is_empty(), "never 'Session did not survive a restart': {errors:?}");
}

/// an intentional stop's running Grok turn is continued by the next host, the teardown's rows kept
#[rt::test]
async fn a_running_grok_turn_is_continued_by_the_next_host() {
    let rig = boot_host(("grok", &grok_mock()), &[("ORQUESTER_AGENT_CONTINUE_AFTER_RESTART", "1")]).await;
    let _reaper = Reaper(format!("ORQUESTER_SESSION_ID={}", rig.thread_id));
    // `slow`: the turn runs until something cancels it.
    let (first, log, next) = handover(&rig, "grok", "grok-4.6", &[("GROK_MOCK_SCENARIO", "slow")], || {}).await;
    assert_continued(&rig, &first, &log);
    next.stop().await.unwrap();
    rig.host.stop().await.unwrap();
}

/// an intentional stop's running Codex turn is continued by the next host, the teardown's rows kept
#[rt::test]
async fn a_running_codex_turn_is_continued_by_the_next_host() {
    // A turn that never ends on its own, on a server that numbers its turns from 1; the next host's server numbers from 101, as a real one never reuses an
    // id.
    let first_server = CodexMock::new(MockConfig::turns([MockTurnScript::Silent]));
    let next_server = CodexMock::new(MockConfig { first_turn_seq: Some(100), ..MockConfig::turns([MockTurnScript::Silent]) });
    let rig = boot_host(("codex", &first_server.0.bin), &[("ORQUESTER_AGENT_CONTINUE_AFTER_RESTART", "1")]).await;
    let _reaper = Reaper(format!("ORQUESTER_SESSION_ID={}", rig.thread_id));
    let home = rig.root.join("home");
    let (first, log, next) = handover(&rig, "codex", "gpt-5.5", &[], || write_shim(&home, "codex", &next_server.0.bin)).await;
    assert_continued(&rig, &first, &log);
    let resumed = next_server.0.received().unwrap().into_iter().filter(|frame| frame.method.as_deref() == Some("thread/resume")).count();
    assert_eq!(resumed, 1, "the next host resumed the thread from its cursor");
    next.stop().await.unwrap();
    rig.host.stop().await.unwrap();
}
