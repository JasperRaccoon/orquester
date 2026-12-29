//! Port of apps/daemon/src/boxes/remote/exec/terminals.test.ts
use super::*;
use crate::boxes::remote::exec::run::run_test::short_process;
use orq_boxes_1::boxes::contracts::SessionToolingContribution;
use orq_boxes_client_1::boxes::testing::BoxSysInfoOverrides;
use orq_boxes_remote_1::boxes::remote::exec::testing::{
    FakeAgentConnection, FakeAgentConnectionOptions, FakeAgentRestart, FakeBoxes, FakeProcHandlers, FakeProcResize, FakeProcStream, FakeRunAnswer,
    box_record, fake_agent_connection, fake_boxes,
};
use orq_config_3::config_pkg::StoredBoxProject;
use orq_html_preview_1::plugins::session_env::set_session_node_preload;
use orq_root_6::sessions::{LocalSessionManager, SessionManagerOptions, drain_session_index_writes};
use rt::testing::{read_json, temp_dir};

const PROJECT: &str = "/srv/workspaces/acme/app";

struct Entries;
impl SessionRegistry for Entries {
    fn get(&self, id: &str) -> Option<RegistryEntry> {
        let (name, kind) = match id {
            "bash" => ("Bash", RegistryKind::Shell),
            "claude" => ("Claude Code", RegistryKind::Agent),
            _ => return None,
        };
        let bin = vec![id.to_owned()];
        Some(RegistryEntry { id: id.into(), name: name.into(), kind, bin, enabled: true, resolved_bin: Some(format!("/usr/bin/{id}")), ..Default::default() })
    }
}

/// A host backend double that records what reached it.
#[derive(Default)]
struct HostDouble {
    lifecycle: SessionLifecycle,
    created: RefCell<Vec<CreateSessionRequest>>,
    persisted: Cell<u32>,
}
#[async_trait(?Send)]
impl ISessionManager for HostDouble {
    fn lifecycle(&self) -> &SessionLifecycle {
        &self.lifecycle
    }
    async fn create(&self, req: CreateSessionRequest) -> Result<SessionSummary> {
        self.created.borrow_mut().push(req.clone());
        Ok(SessionSummary {
            id: "host-1".into(),
            kind: RegistryKind::Shell,
            ref_id: req.ref_id,
            title: "Bash".into(),
            project_path: req.project_path.unwrap_or_default(),
            cwd: "/".into(),
            cols: 80,
            rows: 24,
            status: SessionStatus::Running,
            created_at: "2026-01-01T00:00:00.000Z".into(),
            ..Default::default()
        })
    }
    fn list(&self, _project_path: Option<&str>) -> Vec<SessionSummary> {
        Vec::new()
    }
    fn get(&self, _id: &str) -> Option<SessionSummary> {
        None
    }
    async fn scrollback(&self, _id: &str) -> String {
        String::new()
    }
    fn activity(&self, _id: &str) -> Option<SessionActivity> {
        None
    }
    fn agent_event(&self, _id: &str, _req: &AgentEventRequest) -> bool {
        false
    }
    fn input(&self, _id: &str, _data: &str) {}
    fn resize(&self, _id: &str, _cols: i64, _rows: i64) {}
    fn rename(&self, _id: &str, _title: &str, _opts: RenameSessionOptions) -> Option<SessionSummary> {
        None
    }
    fn reorder(&self, _project_path: &str, _ids: &[String]) {}
    fn close(&self, _id: &str) -> bool {
        false
    }
    fn close_by_project_prefix(&self, _prefix: &str) {}
    fn subscribe(&self, _id: &str, _on_output: Rc<dyn Fn(&str)>, _on_exit: Rc<dyn Fn(i64)>) -> Subscription {
        Subscription::new(|| ())
    }
    fn shutdown(&self) {}
    async fn reattach(&self) -> Result<()> {
        Ok(())
    }
    fn live_account_ids(&self) -> IndexSet<String> {
        IndexSet::new()
    }
    fn persist_index_now(&self) {
        self.persisted.set(self.persisted.get() + 1);
    }
}

struct Tooling;
#[async_trait(?Send)]
impl BoxToolingProvisioner for Tooling {
    async fn provision(&self, _box_id: &str, _signal: AbortSignal) -> Result<()> {
        Ok(())
    }
    fn contribution(&self, _box_id: &str) -> SessionToolingContribution {
        SessionToolingContribution {
            path_prepend: vec!["/var/lib/orq-agent/tools/bin".into()],
            env: IndexMap::from([("TSRS_ENGINE".into(), "tsrs".into())]),
            node_require: vec!["/var/lib/orq-agent/tools/preload.cjs".into()],
        }
    }
}

#[derive(Default)]
struct RigOptions {
    tmux: bool,
    tmux_alive: bool,
    tooling: bool,
    on_has_session: Option<Rc<dyn Fn()>>,
    pending_kills_file: Option<String>,
}

struct Rig {
    connection: Rc<FakeAgentConnection>,
    boxes: FakeBoxes,
    box_: Rc<BoxTerminalManager>,
    host: Rc<HostDouble>,
    sessions: Rc<BoxAwareSessionManager>,
    tmux_calls: Rc<RefCell<Vec<Vec<String>>>>,
}
impl Drop for Rig {
    fn drop(&mut self) {
        self.box_.dispose();
    }
}

fn rig(options: RigOptions) -> Rig {
    let tmux_calls: Rc<RefCell<Vec<Vec<String>>>> = Rc::default();
    let (calls, tmux_alive, on_has_session) = (tmux_calls.clone(), options.tmux_alive, options.on_has_session);
    let connection = fake_agent_connection(FakeAgentConnectionOptions {
        sys: BoxSysInfoOverrides {
            tmux: Some(options.tmux),
            shell: Some("/bin/bash".into()),
            home: Some("/home/box".into()),
            agent_path: Some("/opt/orq/orq-agent".into()),
            ..Default::default()
        },
        // An echoing shell: every input comes back as `echo:<input>`.
        behavior: Some(Rc::new(|control| {
            let control = Rc::downgrade(control);
            let echo = move |data: &str| {
                if let Some(control) = control.upgrade() {
                    control.write(format!("echo:{data}"), FakeProcStream::Stdout);
                }
            };
            FakeProcHandlers { on_input: Some(Rc::new(echo)), on_signal: None }
        })),
        run: Some(Rc::new(move |spec| {
            let answer = |code: i64, stdout: Option<&str>| Some(FakeRunAnswer { code, stdout: stdout.map(str::to_owned), stderr: None });
            if spec.command == "tmux" {
                calls.borrow_mut().push(spec.args.clone());
                return match spec.args.get(2).map(String::as_str) {
                    Some("has-session") => {
                        if let Some(asked) = &on_has_session {
                            asked();
                        }
                        answer(i64::from(!tmux_alive), None)
                    }
                    Some("display-message") => answer(0, Some("0\n")),
                    Some("capture-pane") => answer(0, Some("captured pane\n")),
                    _ => answer(0, None),
                };
            }
            if spec.command == "/bin/sh" { answer(0, Some("/usr/local/bin:/usr/bin:/bin")) } else { None }
        })),
        ..Default::default()
    });
    let boxes = fake_boxes();
    let project = StoredBoxProject { workspace: "acme".into(), name: "app".into(), path: PROJECT.into(), ..Default::default() };
    boxes.add(box_record("box-1", |record| record.project = Some(Some(project))), Some(connection.clone()));
    let temporary = box_record("tmp-1", |record| {
        record.purpose = "temporary".into();
        record.thread_id = Some(Some("t-1".into()));
    });
    boxes.add(temporary, Some(connection.clone()));
    let box_ = BoxTerminalManager::new(BoxTerminalDeps {
        tooling: options.tooling.then(|| Rc::new(Tooling) as Rc<dyn BoxToolingProvisioner>),
        pending_kills_file: options.pending_kills_file,
        ..BoxTerminalDeps::new(boxes.registry.clone(), boxes.hub.clone())
    });
    let host = Rc::new(HostDouble::default());
    let sessions = BoxAwareSessionManager::new(host.clone(), box_.clone(), Rc::new(Entries));
    Rig { connection, boxes, box_, host, sessions, tmux_calls }
}

fn shell(project_path: Option<&str>) -> CreateSessionRequest {
    CreateSessionRequest { kind: RegistryKind::Shell, ref_id: "bash".into(), project_path: project_path.map(str::to_owned), ..Default::default() }
}

/// Resolves with what a session printed, once it holds `text` (the test's event, never a sleep).
fn next_output(sessions: &dyn ISessionManager, id: &str, text: &'static str) -> Promise<String> {
    let next = Deferred::new();
    let found = next.promise();
    let seen = RefCell::new(String::new());
    let listening: Rc<RefCell<Option<Subscription>>> = Rc::default();
    let own = listening.clone();
    let on_output = move |data: &str| {
        seen.borrow_mut().push_str(data);
        if seen.borrow().contains(text) {
            if let Some(subscription) = own.take() {
                subscription.off();
            }
            next.resolve(seen.borrow().clone());
        }
    };
    listening.replace(Some(sessions.subscribe(id, Rc::new(on_output), Rc::new(|_| ()))));
    found
}

fn once<T: Clone + 'static>(emitter: &Emitter<T>) -> Promise<T> {
    let next = Deferred::new();
    let found = next.promise();
    emitter.once(move |event| _ = next.resolve(event.clone()));
    found
}

fn detached(connection: &FakeAgentConnection) -> BoxExecOptions {
    connection.execs.borrow().iter().find(|exec| exec.detach.is_some()).cloned().expect("a detached exec")
}
fn env(exec: &BoxExecOptions, name: &str) -> Option<String> {
    exec.env.as_ref().and_then(|env| env.get(name).cloned())
}
/// What the merged "output" says from now on.
fn sniff(sessions: &BoxAwareSessionManager) -> Rc<RefCell<String>> {
    let sniffed: Rc<RefCell<String>> = Rc::default();
    let into = sniffed.clone();
    sessions.lifecycle.output.on(move |output| into.borrow_mut().push_str(&output.data));
    sniffed
}
fn new_session_args(exec: &BoxExecOptions) -> Vec<String> {
    exec.args.iter().skip_while(|arg| *arg != "new-session").take(4).cloned().collect()
}

/// "a box project's terminal runs a detached login shell in the box; input, output, resize work"
#[rt::test]
async fn a_box_projects_terminal_runs_a_detached_login_shell_in_the_box() {
    let r = rig(RigOptions::default());
    set_session_node_preload(Some("/host/appdir/plugins/preload.cjs"));
    let created = once(&r.sessions.lifecycle.created);
    let req = CreateSessionRequest { cols: Some(100), rows: Some(30), initial_command: Some("npm run dev".into()), ..shell(Some(PROJECT)) };
    let summary = r.sessions.create(req).await.unwrap();
    set_session_node_preload(None);
    let id = &summary.id;
    assert_eq!(created.await.id, *id);
    assert_eq!(summary.box_id.as_deref(), Some("box-1"));
    assert_eq!(summary.cwd, PROJECT);
    assert_eq!(r.host.created.borrow().len(), 0, "the host backend never sees a box terminal");

    let spawned = detached(&r.connection);
    assert_eq!(spawned.command, "/bin/bash");
    assert_eq!(spawned.args, ["-l"]);
    assert_eq!(spawned.cwd.as_deref(), Some(PROJECT));
    assert_eq!(spawned.detach, Some(BoxDetachSpec { proc_id: id.clone(), buffer_bytes: None }));
    assert_eq!(spawned.pty, Some(BoxPtySpec { cols: 100, rows: 30, term: Some("xterm-256color".into()) }));
    assert_eq!(env(&spawned, "TERM").as_deref(), Some("xterm-256color"));
    assert_eq!(env(&spawned, "GIT_CONFIG_COUNT"), None, "no git credential helper: a box never gets a token");
    assert_eq!(env(&spawned, "GIT_SSH_COMMAND"), None);
    assert_eq!(env(&spawned, "NODE_OPTIONS"), None, "the host preload never reaches a box");

    let control = r.connection.proc(id).unwrap();
    let sniffed = sniff(&r.sessions);
    let output = next_output(&*r.sessions, id, "echo:ls\n");
    r.sessions.input(id, "ls\n");
    output.await;
    assert_eq!(*control.input.borrow(), ["npm run dev\n", "ls\n"], "initialCommand is typed into the shell, once");
    assert!(sniffed.borrow().contains("echo:ls"), "the project's URL watcher hears its box terminals");
    let buffer = r.sessions.scrollback(id).await;
    assert!(buffer.find("echo:npm run dev\n").is_some_and(|at| buffer[at..].contains("echo:ls\n")), "{buffer}");

    r.sessions.resize(id, 120, 40);
    assert_eq!(*control.resizes.borrow(), [FakeProcResize { cols: 120, rows: 40 }]);
    assert_eq!(r.sessions.get(id).unwrap().cols, 120);
    assert!(r.host.persisted.get() > 0, "box records are persisted through the host's index writer");
    assert_eq!(r.sessions.list(Some(PROJECT)).iter().map(|session| &session.id).collect::<Vec<_>>(), [id]);
}

/// "a shell that is over at once opens its tab, keeps its output and ends it"
#[rt::test]
async fn a_shell_whose_exit_arrives_with_its_spawn_ends_the_tab() {
    let r = rig(RigOptions::default());
    r.connection.exec.replace(Rc::new(|_| Ok(short_process("bye\n", 3))));
    let exited = once(&r.sessions.lifecycle.exited);
    let summary = r.sessions.create(shell(Some(PROJECT))).await.unwrap();
    let ended = exited.await;
    assert_eq!((ended.id.as_str(), ended.status, ended.exit_code), (summary.id.as_str(), SessionStatus::Exited, Some(3)));
    assert_eq!(r.sessions.scrollback(&summary.id).await, "bye\n");
}

/// "with tmux in the box the shell is a private tmux session; close kills it"
#[rt::test]
async fn with_tmux_in_the_box_the_shell_is_a_private_tmux_session_and_close_kills_it() {
    let r = rig(RigOptions { tmux: true, tooling: true, ..Default::default() });
    let summary = r.sessions.create(shell(Some(PROJECT))).await.unwrap();
    let (id, name) = (&summary.id, format!("orq-{}", summary.id));
    let spawned = detached(&r.connection);
    assert_eq!(spawned.command, "tmux");
    assert_eq!(spawned.args[..2], ["-L", BOX_TMUX_SERVER]);
    assert_eq!(new_session_args(&spawned), ["new-session", "-A", "-s", &name]);
    let has = |arg: &str| spawned.args.iter().any(|own| own == arg);
    assert!(has("PATH=/var/lib/orq-agent/tools/bin:/usr/local/bin:/usr/bin:/bin"));
    assert!(has("NODE_OPTIONS=--require \"/var/lib/orq-agent/tools/preload.cjs\""));
    assert_eq!(env(&spawned, "TSRS_ENGINE").as_deref(), Some("tsrs"));

    assert_eq!(r.sessions.scrollback(id).await, "captured pane\n");

    let control = r.connection.proc(id).unwrap();
    let closed = once(&r.sessions.lifecycle.closed);
    let released = r.connection.next_call("proc.release");
    assert!(r.sessions.close(id));
    assert_eq!(closed.await.id, *id);
    // Ending the client (SIGHUP), then its tmux session, then releasing the procId.
    assert_eq!(released.await, json!({ "procId": id }));
    assert!(r.tmux_calls.borrow().iter().any(|args| args[2] == "kill-session" && args.contains(&name)));
    assert_eq!(*control.signals.borrow(), ["SIGHUP"]);
    assert_eq!(r.sessions.get(id), None);
}

/// "terminal agents are refused in boxes; host projects go to the host backend"
#[rt::test]
async fn terminal_agents_are_refused_in_boxes_and_host_projects_go_to_the_host_backend() {
    let r = rig(RigOptions::default());
    let agent = CreateSessionRequest { kind: RegistryKind::Agent, ref_id: "claude".into(), project_path: Some(PROJECT.into()), ..Default::default() };
    let error = r.sessions.create(agent).await.unwrap_err();
    assert!(error.is::<SessionError>());
    assert!(error.message().contains("can't run in a box"));
    assert_eq!(r.connection.execs.borrow().len(), 0);
    let host = r.sessions.create(shell(Some("/srv/workspaces/acme/other"))).await.unwrap();
    assert_eq!(host.id, "host-1");
    assert_eq!(r.host.created.borrow().len(), 1);
}

/// "an explicit boxId opens a temporary box's terminal in the box user's home; a destroyed box refuses"
#[rt::test]
async fn an_explicit_box_id_opens_a_temporary_boxs_terminal_and_a_destroyed_box_refuses() {
    let r = rig(RigOptions::default());
    let in_box = |box_id: &str, project: Option<&str>| CreateSessionRequest { box_id: Some(box_id.into()), ..shell(project) };
    let summary = r.sessions.create(in_box("tmp-1", Some("/srv/workspaces/acme/chat-project"))).await.unwrap();
    assert_eq!(summary.box_id.as_deref(), Some("tmp-1"));
    assert_eq!(summary.cwd, "/home/box");
    assert_eq!(summary.project_path, "/srv/workspaces/acme/chat-project");
    assert_eq!(detached(&r.connection).cwd.as_deref(), Some("/home/box"));

    // Its output is not taken for the (host) project's dev servers.
    let sniffed = sniff(&r.sessions);
    let seen = next_output(&*r.sessions, &summary.id, "localhost:5173");
    r.connection.proc(&summary.id).unwrap().write("http://localhost:5173\n", FakeProcStream::Stdout);
    seen.await;
    assert_eq!(*sniffed.borrow(), "");

    r.boxes.update("tmp-1", |record| record.state = "destroyed".into());
    assert_eq!(r.sessions.get(&summary.id).unwrap().status, SessionStatus::Exited, "a destroyed box ends its terminals");
    assert!(r.sessions.create(in_box("tmp-1", None)).await.unwrap_err().message().contains("destroyed"));
    assert!(r.sessions.create(in_box("nope", None)).await.unwrap_err().message().contains("no box"));
}

/// "a dropped link detaches the shell; reconnecting reattaches from the last offset without loss or repeats"
#[rt::test]
async fn a_dropped_link_detaches_the_shell_and_reconnecting_reattaches_from_the_last_offset() {
    let r = rig(RigOptions::default());
    let id = r.sessions.create(shell(Some(PROJECT))).await.unwrap().id;
    let control = r.connection.proc(&id).unwrap();
    let first = next_output(&*r.sessions, &id, "one\n");
    control.write("one\n", FakeProcStream::Stdout);
    first.await;

    r.connection.drop_link();
    control.write("while-away\n", FakeProcStream::Stdout);
    assert_eq!(r.sessions.get(&id).unwrap().status, SessionStatus::Running, "the tab stays open while the box is away");

    let resumed = next_output(&*r.sessions, &id, "while-away\n");
    r.connection.restore_link();
    assert_eq!(resumed.await, "while-away\n");

    let live = next_output(&*r.sessions, &id, "echo:pwd\n");
    r.sessions.input(&id, "pwd\n");
    live.await;
    assert_eq!(r.sessions.scrollback(&id).await, "one\nwhile-away\necho:pwd\n");
}

/// "a resize made while the box is away reaches the PTY once the shell is reattached"
#[rt::test]
async fn a_resize_made_while_the_box_is_away_reaches_the_pty_once_the_shell_is_reattached() {
    let r = rig(RigOptions::default());
    let id = r.sessions.create(CreateSessionRequest { cols: Some(80), rows: Some(24), ..shell(Some(PROJECT)) }).await.unwrap().id;
    let control = r.connection.proc(&id).unwrap();
    r.connection.drop_link();
    r.sessions.resize(&id, 132, 50);
    assert_eq!(control.resizes.borrow().len(), 0, "no process to tell while away");
    assert_eq!(r.sessions.get(&id).unwrap().cols, 132);

    let resumed = next_output(&*r.sessions, &id, "back\n");
    control.write("back\n", FakeProcStream::Stdout);
    r.connection.restore_link();
    resumed.await;
    assert_eq!(*control.resizes.borrow(), [FakeProcResize { cols: 132, rows: 50 }]);
}

/// "a terminal closed while its box is away is ended on reconnect, across a daemon restart"
#[rt::test]
async fn a_terminal_closed_while_its_box_is_away_is_ended_on_reconnect_across_a_daemon_restart() {
    let dir = temp_dir("orq-box-terminals-");
    let pending_kills_file = dir.join("boxes/pending-terminal-kills.json");
    let r = rig(RigOptions { pending_kills_file: Some(pending_kills_file.clone()), ..Default::default() });
    let id = r.sessions.create(shell(Some(PROJECT))).await.unwrap().id;
    let control = r.connection.proc(&id).unwrap();
    r.connection.drop_link();
    assert!(r.sessions.close(&id));
    r.box_.pending_kills_saved().await;
    assert_eq!(read_json(&pending_kills_file), json!({ "version": 1, "kills": [{ "boxId": "box-1", "procId": id }] }));

    // The daemon restarts before the box is back: the new manager still owes the kill.
    r.box_.dispose();
    let box2 = BoxTerminalManager::new(BoxTerminalDeps {
        pending_kills_file: Some(pending_kills_file.clone()),
        ..BoxTerminalDeps::new(r.boxes.registry.clone(), r.boxes.hub.clone())
    });
    assert_eq!(box2.pending_kills(), IndexMap::from([("box-1".to_owned(), vec![id.clone()])]));
    let released = r.connection.next_call("proc.release");
    r.connection.restore_link();
    assert_eq!(released.await, json!({ "procId": id }));
    assert_eq!(*control.signals.borrow(), ["SIGHUP"]);
    assert!(!BoxConnection::detached_procs(&*r.connection).iter().any(|proc| proc.proc_id == id), "nothing left in the box");
    box2.pending_kills_saved().await;
    assert!(box2.pending_kills().is_empty());
    assert_eq!(read_json(&pending_kills_file), json!({ "version": 1, "kills": [] }));
    box2.dispose();
}

/// "a shell whose start the box could not confirm fails the create, and is ended once the box is back"
#[rt::test]
async fn a_shell_whose_start_the_box_could_not_confirm_fails_the_create_and_is_ended_once_the_box_is_back() {
    let r = rig(RigOptions::default());
    r.connection.withhold_opens(1);
    let started = r.connection.next_exec(|spec| spec.detach.is_some());
    let sessions = r.sessions.clone();
    let created = rt::spawn(async move { sessions.create(shell(Some(PROJECT))).await });
    let proc_id = started.await.detach.unwrap().proc_id;
    let control = r.connection.proc(&proc_id).unwrap();
    r.connection.drop_link();
    let refused = created.await.unwrap_err();
    assert!(refused.message().contains("Could not start a shell in the box"), "{refused}");
    assert!(r.sessions.list(None).is_empty());

    let released = r.connection.next_call("proc.release");
    r.connection.restore_link();
    assert_eq!(released.await, json!({ "procId": proc_id }));
    assert_eq!(*control.signals.borrow(), ["SIGHUP"]);
}

/// "a tab closed while its shell is being reattached ends the shell once the box confirms the attach"
#[rt::test]
async fn a_tab_closed_while_its_shell_is_being_reattached_ends_the_shell_once_the_box_confirms_the_attach() {
    let r = rig(RigOptions::default());
    let id = r.sessions.create(shell(Some(PROJECT))).await.unwrap().id;
    let control = r.connection.proc(&id).unwrap();
    r.connection.drop_link();
    r.connection.withhold_opens(1);
    let listed = r.connection.next_call("proc.list");
    r.connection.restore_link();
    listed.await;
    // The close cannot end the shell itself: the box does not answer it.
    r.connection.request.replace(Rc::new(|_, _, _| Box::pin(async { Err(Error::new("no answer")) })));
    assert!(r.sessions.close(&id));
    assert!(control.signals.borrow().is_empty());
    r.connection.confirm_opens();
    assert_eq!(*control.signals.borrow(), ["SIGHUP"]);
}

/// "the shell's exit ends the tab and releases its procId"
#[rt::test]
async fn the_shells_exit_ends_the_tab_and_releases_its_proc_id() {
    let r = rig(RigOptions::default());
    let id = r.sessions.create(shell(Some(PROJECT))).await.unwrap().id;
    let exited = once(&r.sessions.lifecycle.exited);
    r.connection.proc(&id).unwrap().exit(Some(3), None);
    let done = exited.await;
    assert_eq!((done.id, done.exit_code), (id.clone(), Some(3)));
    assert!(r.connection.calls.borrow().iter().any(|call| call.method == "proc.release" && call.params["procId"] == id));
    assert_eq!(r.box_.records().len(), 0, "an ended terminal is not persisted");
}

/// "sessions.json keeps box terminals (boxId) and a restarted daemon reattaches them from the box buffer"
#[rt::test]
async fn sessions_json_keeps_box_terminals_and_a_restarted_daemon_reattaches_them() {
    let dir = temp_dir("orq-box-terminals-");
    let index_path = dir.join("sessions.json");
    let r = rig(RigOptions::default());
    // The direct-PTY host backend owns the index; the box terminals contribute.
    let daemon = |box_: &Rc<BoxTerminalManager>| {
        let options = SessionManagerOptions { index_contributor: Some(compose_index_contributors(vec![box_.index_contributor()])), ..Default::default() };
        BoxAwareSessionManager::new(LocalSessionManager::new(Rc::new(Entries), options, Some(index_path.clone())), box_.clone(), Rc::new(Entries))
    };
    let sessions1 = daemon(&r.box_);
    let id = sessions1.create(CreateSessionRequest { title: Some("dev server".into()), ..shell(Some(PROJECT)) }).await.unwrap().id;
    r.connection.proc(&id).unwrap().write("ready on http://localhost:5173\n", FakeProcStream::Stdout);
    drain_session_index_writes(Some(&index_path)).await;
    let written = read_json(&index_path);
    let written: Vec<_> = written["sessions"].as_array().unwrap().iter().map(|session| json!([session["id"], session["boxId"], session["title"]])).collect();
    assert_eq!(written, [json!([id, "box-1", "dev server"])]);

    // The daemon goes away; the shell keeps running and printing in the box.
    sessions1.shutdown();
    r.box_.dispose();
    r.connection.drop_link();
    r.connection.proc(&id).unwrap().write("served /\n", FakeProcStream::Stdout);

    // Second run: a fresh manager adopts the record and reattaches once the box connects.
    let box2 = BoxTerminalManager::new(BoxTerminalDeps::new(r.boxes.registry.clone(), r.boxes.hub.clone()));
    let sessions2 = daemon(&box2);
    sessions2.reattach().await.unwrap();
    let adopted = sessions2.get(&id).unwrap();
    assert_eq!((adopted.status, adopted.box_id.as_deref()), (SessionStatus::Running, Some("box-1")));
    let replayed = next_output(&*sessions2, &id, "served /\n");
    r.connection.restore_link();
    assert_eq!(replayed.await, "ready on http://localhost:5173\nserved /\n", "the hot scrollback is rebuilt from the box's buffer");

    let echoed = next_output(&*sessions2, &id, "echo:after\n");
    sessions2.input(&id, "after\n");
    echoed.await;
    box2.dispose();
    drain_session_index_writes(Some(&index_path)).await;
}

/// "after an orq-agent restart (forget|lose) a tmux terminal re-joins its tmux session; without one it ends"
#[rt::test]
async fn after_an_orq_agent_restart_a_tmux_terminal_rejoins_its_session_and_without_one_it_ends() {
    for mode in [FakeAgentRestart::Forget, FakeAgentRestart::Lose] {
        let r = rig(RigOptions { tmux: true, tmux_alive: true, ..Default::default() });
        let id = r.sessions.create(shell(Some(PROJECT))).await.unwrap().id;
        r.connection.drop_link();
        r.connection.restart_agent(mode);
        let rejoin = r.connection.next_exec(|spec| spec.detach.is_some());
        r.connection.restore_link();
        assert_eq!(new_session_args(&rejoin.await), ["new-session", "-A", "-s", &format!("orq-{id}")]);
        assert_eq!(r.sessions.get(&id).unwrap().status, SessionStatus::Running);

        let plain = rig(RigOptions::default());
        let id = plain.sessions.create(shell(Some(PROJECT))).await.unwrap().id;
        plain.connection.drop_link();
        plain.connection.restart_agent(mode);
        let exited = once(&plain.sessions.lifecycle.exited);
        plain.connection.restore_link();
        assert_eq!(exited.await.id, id);
    }
}

/// "a has-session cut off by a dropped link does not end the terminal: the next connect re-joins it"
#[rt::test]
async fn a_has_session_cut_off_by_a_dropped_link_does_not_end_the_terminal() {
    let r = rig(RigOptions { tmux: true, tmux_alive: true, ..Default::default() });
    let id = r.sessions.create(shell(Some(PROJECT))).await.unwrap().id;
    r.connection.drop_link();
    r.connection.restart_agent(FakeAgentRestart::Forget);
    let asked = r.connection.next_exec(|spec| spec.args.get(2).is_some_and(|verb| verb == "has-session"));
    r.connection.restore_link();
    asked.await;
    r.connection.drop_link();
    let rejoin = r.connection.next_exec(|spec| spec.detach.is_some());
    r.connection.restore_link();
    assert_eq!(rejoin.await.detach, Some(BoxDetachSpec { proc_id: id.clone(), buffer_bytes: None }));
    assert_eq!(r.sessions.get(&id).unwrap().status, SessionStatus::Running);
    assert_eq!(r.box_.records().len(), 1, "still in sessions.json");
}

/// "a tab closed while its tmux session is being re-joined starts no new shell in the box"
#[rt::test]
async fn a_tab_closed_while_its_tmux_session_is_being_rejoined_starts_no_new_shell() {
    let close: Rc<RefCell<Option<Box<dyn Fn()>>>> = Rc::default();
    let closing = close.clone();
    let on_has_session: Rc<dyn Fn()> = Rc::new(move || {
        if let Some(close) = closing.take() {
            close();
        }
    });
    let r = rig(RigOptions { tmux: true, tmux_alive: true, on_has_session: Some(on_has_session), ..Default::default() });
    let id = r.sessions.create(shell(Some(PROJECT))).await.unwrap().id;
    let (sessions, closed) = (r.sessions.clone(), id.clone());
    close.replace(Some(Box::new(move || _ = sessions.close(&closed))));
    let released = r.connection.next_call("proc.release");
    // Detached with prefix-d.
    r.connection.proc(&id).unwrap().exit(Some(0), None);
    released.await;
    let next = r.sessions.create(shell(Some(PROJECT))).await.unwrap().id;
    let started: Vec<String> = r.connection.execs.borrow().iter().filter_map(|spec| Some(spec.detach.as_ref()?.proc_id.clone())).collect();
    assert_eq!(started, [id.clone(), next]);
    assert!(r.tmux_calls.borrow().iter().any(|args| args[2] == "kill-session" && args.contains(&format!("orq-{id}"))));
}

/// "a terminal that could not be re-joined while the link stayed up is tried again"
#[rt::test(paused)]
async fn a_terminal_that_could_not_be_rejoined_while_the_link_stayed_up_is_tried_again() {
    let r = rig(RigOptions { tmux: true, tmux_alive: true, ..Default::default() });
    let id = r.sessions.create(shell(Some(PROJECT))).await.unwrap().id;
    let (exec, refused) = (r.connection.exec.borrow().clone(), Cell::new(false));
    r.connection.exec.replace(Rc::new(move |spec| {
        if spec.detach.is_some() && !refused.replace(true) {
            return Err(Error::new("the box is out of memory"));
        }
        exec(spec)
    }));
    let attempt = r.connection.next_exec(|spec| spec.detach.is_some());
    // Detached with prefix-d.
    r.connection.proc(&id).unwrap().exit(Some(0), None);
    attempt.await;
    let (rejoin, failed_at) = (r.connection.next_exec(|spec| spec.detach.is_some()), now_ms());
    assert_eq!(rejoin.await.detach, Some(BoxDetachSpec { proc_id: id.clone(), buffer_bytes: None }));
    assert_eq!(now_ms() - failed_at, 30_000);
    assert_eq!(r.sessions.get(&id).unwrap().status, SessionStatus::Running);
}
