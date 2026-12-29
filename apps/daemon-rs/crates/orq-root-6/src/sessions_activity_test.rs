//! Port of apps/daemon/src/sessions-activity.test.ts
use super::session_initial_command_test::{OneEntry, sh_in};
use super::session_resize_settle_test::TmuxServer;
use super::*;
use orq_api_5::api_pkg::SessionActivityState;

/// "LocalSessionManager raises finished attention when the command exits"
#[rt::test]
async fn the_local_backend_raises_finished_attention_on_exit() {
    let root = rt::testing::temp_dir("orquester-session-exit-");
    let sh = OneEntry::sh(&["-c", "printf 'bye\\n'; exit 3"]);
    let manager = LocalSessionManager::new(Rc::new(sh), SessionManagerOptions::default(), None);
    let order = Rc::new(RefCell::new(Vec::new()));
    let exited = Deferred::new();
    let (log, resolve) = (order.clone(), exited.clone());
    manager.lifecycle().exited.on(move |_| {
        log.borrow_mut().push("exited".to_owned());
        resolve.resolve(());
    });
    let log = order.clone();
    manager.lifecycle().activity.on(move |change| log.borrow_mut().push(format!("activity:{}", change.cause.as_str())));

    let session = manager.create(sh_in(&root)).await.unwrap();
    rt::time::timeout(10_000, exited.promise()).await.expect("an exit");
    let activity = manager.activity(&session.id).unwrap();
    assert_eq!(activity.state, SessionActivityState::Idle);
    assert!(activity.needs_attention_at.flatten().is_some());
    assert_eq!(manager.get(&session.id).unwrap().status, SessionStatus::Exited);
    // The stamp has to land AFTER the "exited" broadcast: that summary carries no activity, so a client resetting on exit would otherwise drop
    // it.
    let order = order.borrow();
    let at = |event: &str| order.iter().position(|seen| seen == event);
    assert!(at("exited").unwrap() < at("activity:exit").unwrap(), "expected exit attention after the exited event, got {order:?}");
    manager.close_all();
}

/// A tmux whose attach client prints a version and exits, and whose `has_session` says it was asked and answers when `alive` does.
struct FakeTmux {
    alive: RefCell<Deferred<Result<bool>>>,
    asked: Deferred<()>,
    /// `None`: tmux cannot tell.
    live: Option<Vec<String>>,
    /// The session no PTY can be had for.
    refused: RefCell<Option<String>>,
    attached: RefCell<Vec<String>>,
    killed: RefCell<Vec<String>>,
}
#[async_trait(?Send)]
impl SessionTmux for FakeTmux {
    async fn new_session(&self, _opts: NewSessionOptions) -> Result<()> {
        Ok(())
    }
    fn attach_args(&self, _id: &str) -> Vec<String> {
        vec!["-V".to_owned()]
    }
    fn spawn_attach(&self, id: &str, options: IPtyForkOptions) -> Result<IPty> {
        if self.refused.borrow().as_deref() == Some(id) {
            return Err(Error::new("forkpty(3) failed."));
        }
        self.attached.borrow_mut().push(id.to_owned());
        pty::spawn("tmux", &self.attach_args(id), options)
    }
    async fn capture_pane(&self, _id: &str) -> String {
        String::new()
    }
    async fn has_session(&self, _id: &str) -> Result<bool> {
        self.asked.resolve(());
        let answer = self.alive.borrow().promise();
        answer.await
    }
    async fn list_sessions(&self) -> Result<Vec<String>> {
        self.live.clone().ok_or_else(|| Error::new("tmux list-sessions failed (1): "))
    }
    async fn window_sizes(&self) -> IndexMap<String, TerminalSize> {
        IndexMap::new()
    }
    async fn client_sizes(&self, _id: &str) -> Vec<TerminalSize> {
        vec![]
    }
    async fn set_window_size_latest(&self) {}
    async fn scrub_global_secrets(&self) {}
    async fn inherited_env_value(&self, _key: &str) -> Option<String> {
        None
    }
    async fn session_env(&self, _id: &str) -> Option<Env> {
        None
    }
    async fn kill_session(&self, id: &str) {
        self.killed.borrow_mut().push(id.to_owned());
    }
}
fn fake_tmux() -> Rc<FakeTmux> {
    tmux_of(Some(vec![]))
}
fn tmux_of(live: Option<Vec<String>>) -> Rc<FakeTmux> {
    Rc::new(FakeTmux {
        alive: RefCell::default(),
        asked: Deferred::new(),
        live,
        refused: RefCell::default(),
        attached: RefCell::default(),
        killed: RefCell::default(),
    })
}

/// "a create that cannot write its launch script leaves no session behind"
#[rt::test]
async fn a_create_that_cannot_write_its_launch_script_leaves_no_session() {
    let root = rt::testing::temp_dir("orquester-session-script-");
    let extra = SessionExtraEnv { env: Env::from([("TOKEN_DIR".to_owned(), "/x".to_owned())]), unset: vec![], account_id: Some("account".to_owned()) };
    let resolve: ResolveSessionExtraEnv = Rc::new(move |_, _| {
        let extra = extra.clone();
        Box::pin(async move { Ok(Some(extra)) })
    });
    let options = SessionManagerOptions { resolve_extra_env: Some(resolve), ..Default::default() };
    let manager = SessionManager::new(Rc::new(OneEntry::sh(&[])), fake_tmux(), root.join("sessions.json"), options);
    rt::env::set("TMPDIR", root.join("missing"));
    assert!(manager.create(sh_in(&root)).await.unwrap_err().is::<SessionError>());
    assert!(manager.list(None).is_empty());
    assert!(manager.live_account_ids().is_empty());
}

/// "a tab closed while its exit is being checked emits no exited after closed"
#[rt::test]
async fn a_tab_closed_while_its_exit_is_checked_emits_no_exited() {
    let root = rt::testing::temp_dir("orquester-session-closing-");
    let tmux = fake_tmux();
    let manager = SessionManager::new(Rc::new(OneEntry::sh(&[])), tmux.clone(), root.join("sessions.json"), SessionManagerOptions::default());
    let events = Rc::new(RefCell::new(Vec::new()));
    let (closed, exited) = (events.clone(), events.clone());
    manager.lifecycle().closed.on(move |_| closed.borrow_mut().push("closed"));
    manager.lifecycle().exited.on(move |_| exited.borrow_mut().push("exited"));
    let session = manager.create(sh_in(&root)).await.unwrap();
    tmux.asked.promise().await;
    manager.close(&session.id);
    tmux.alive.borrow().resolve(Ok(false));
    rt::promise::after_microtasks(12).await;
    assert_eq!(*events.borrow(), ["closed"]);
    drain_session_index_writes(None).await;
}

/// "an agent whose requested account did not resolve is refused on both backends"
#[rt::test]
async fn an_agent_whose_requested_account_did_not_resolve_is_refused() {
    let root = rt::testing::temp_dir("orquester-session-account-");
    let launched = Rc::new(Cell::new(0));
    let count = launched.clone();
    let options = SessionManagerOptions {
        // What the accounts service answers for an account that is gone or of another agent: the System login.
        resolve_extra_env: Some(Rc::new(|_, _| Box::pin(async { Ok(None) }))),
        on_agent_launch: Some(Rc::new(move |_, _| {
            count.set(count.get() + 1);
            Box::pin(async { Ok(()) })
        })),
        ..Default::default()
    };
    let agent = || Rc::new(agent_entry());
    let managers: [Rc<dyn ISessionManager>; 2] = [
        SessionManager::new(agent(), fake_tmux(), root.join("sessions.json"), options.clone()),
        LocalSessionManager::new(agent(), options, None),
    ];
    for manager in managers {
        launched.set(0);
        let refused = manager.create(under(&root, "gone")).await.unwrap_err();
        assert!(refused.is::<SessionError>());
        assert_eq!(refused.message(), "That account cannot run \"sh\".");
        assert!(manager.list(None).is_empty());
        assert_eq!(launched.get(), 0);
        let system = manager.create(under(&root, SYSTEM_ACCOUNT_ID)).await.unwrap();
        assert_eq!(system.account_id, None);
        assert_eq!(launched.get(), 1);
        manager.close_by_project_prefix(&root);
    }
    drain_session_index_writes(None).await;
}
fn agent_entry() -> OneEntry {
    let mut entry = OneEntry::sh(&["-c", "sleep 600"]);
    entry.0.kind = RegistryKind::Agent;
    entry
}
fn under(root: &str, account_id: &str) -> CreateSessionRequest {
    CreateSessionRequest { kind: RegistryKind::Agent, account_id: Some(account_id.to_owned()), ..sh_in(root) }
}

/// "tmux: a tab whose attach PTY cannot be spawned on boot keeps its record, and the next resize attaches it"
#[rt::test]
async fn a_tab_whose_attach_pty_cannot_be_spawned_on_boot_keeps_its_record() {
    let root = rt::testing::temp_dir("orquester-session-attach-");
    let record = |id: &str, order: i64| {
        json!({
            "id": id, "title": id, "order": order, "projectPath": root.path(), "refId": "sh", "kind": "shell", "cwd": root.path(),
            "createdAt": "2026-09-21T00:00:00.000Z", "cols": 80, "rows": 24
        })
    };
    let index = json!({ "version": 1, "sessions": [record("one", 0), record("two", 1)] });
    let index_path = root.write("sessions.json", &index.to_string());
    let tmux = Rc::new(FakeTmux {
        alive: RefCell::default(),
        asked: Deferred::new(),
        live: Some(vec!["one".to_owned(), "two".to_owned()]),
        refused: RefCell::new(Some("one".to_owned())),
        attached: RefCell::default(),
        killed: RefCell::default(),
    });
    let manager = SessionManager::new(Rc::new(OneEntry::sh(&[])), tmux.clone(), index_path.as_str(), SessionManagerOptions::default());
    manager.reattach().await.unwrap();
    let listed: Vec<_> = manager.list(None).into_iter().map(|session| (session.id, session.status)).collect();
    assert_eq!(listed, [("one".to_owned(), SessionStatus::Running), ("two".to_owned(), SessionStatus::Running)]);
    assert_eq!(*tmux.attached.borrow(), ["two"]);
    let written = rt::testing::read_json(&index_path);
    let ids: Vec<_> = written["sessions"].as_array().unwrap().iter().map(|session| session["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["one", "two"]);

    tmux.refused.take();
    manager.resize("one", 80, 24);
    assert_eq!(*tmux.attached.borrow(), ["two", "one"]);
    manager.close_all();
    drain_session_index_writes(None).await;
}

/// "tmux: a boot where tmux cannot list its sessions keeps every tab and unclaimed pane"
#[rt::test]
async fn a_boot_where_tmux_cannot_list_its_sessions_keeps_every_tab() {
    let root = rt::testing::temp_dir("orquester-session-unlisted-");
    let record = json!({
        "id": "one", "title": "one", "order": 0, "projectPath": root.path(), "refId": "sh", "kind": "shell", "cwd": root.path(),
        "createdAt": "2026-09-21T00:00:00.000Z", "cols": 80, "rows": 24
    });
    let index_path = root.write("sessions.json", &json!({ "version": 1, "sessions": [record], "unclaimedPanes": ["pane"] }).to_string());
    let tmux = Rc::new(FakeTmux {
        alive: RefCell::default(),
        asked: Deferred::new(),
        live: None,
        refused: RefCell::default(),
        attached: RefCell::default(),
        killed: RefCell::default(),
    });
    tmux.alive.borrow().resolve(Ok(true));
    let manager = SessionManager::new(Rc::new(OneEntry::sh(&[])), tmux, index_path.as_str(), SessionManagerOptions::default());
    manager.reattach().await.unwrap();
    let listed: Vec<_> = manager.list(None).into_iter().map(|session| (session.id, session.status)).collect();
    assert_eq!(listed, [("one".to_owned(), SessionStatus::Running)]);
    assert_eq!(manager.unclaimed_panes(), ["pane"]);
    let written = rt::testing::read_json(&index_path);
    assert_eq!((&written["sessions"][0]["id"], &written["unclaimedPanes"]), (&json!("one"), &json!(["pane"])));
    manager.close_all();
    drain_session_index_writes(None).await;
}

/// "tmux: panes an unreadable index lost while tmux could not list them are unclaimed, not reaped, at a later boot"
#[rt::test]
async fn panes_lost_while_tmux_could_not_list_them_are_unclaimed_at_a_later_boot() {
    let root = rt::testing::temp_dir("orquester-session-unlisted-");
    let index_path = root.write("sessions.json", "{");
    // A boot (`None`: tmux cannot tell): whether the reattach was complete, the panes it left unclaimed, and those it reaped.
    let boot = async |live: Option<&[&str]>| {
        let tmux = tmux_of(live.map(|live| live.iter().map(|id| (*id).to_owned()).collect()));
        let manager = SessionManager::new(Rc::new(OneEntry::sh(&[])), tmux.clone(), index_path.as_str(), SessionManagerOptions::default());
        let complete = manager.reattach().await.is_ok();
        rt::promise::after_microtasks(12).await;
        (complete, manager.unclaimed_panes(), tmux.killed.borrow().clone())
    };
    // Not complete: the boot sweeps would take what the panes still use for orphans.
    assert_eq!(boot(None).await, (false, vec![], vec![]));
    assert_eq!(boot(None).await, (false, vec![], vec![]));
    assert_eq!(boot(Some(&["pane"])).await, (true, vec!["pane".to_owned()], vec![]));
    assert_eq!(boot(Some(&["pane", "orphan"])).await, (true, vec!["pane".to_owned()], vec!["orphan".to_owned()]));
    drain_session_index_writes(None).await;
}

/// "tmux: a boot that finds only the corrupt index an earlier one moved aside is no first run: its panes are unclaimed, not reaped"
#[rt::test]
async fn a_boot_that_finds_only_a_corrupt_index_moved_aside_is_no_first_run() {
    let root = rt::testing::temp_dir("orquester-session-aside-");
    let index_path = root.write("sessions.json", "{");
    let boot = async || {
        let tmux = tmux_of(Some(vec!["pane".to_owned()]));
        let manager = SessionManager::new(Rc::new(OneEntry::sh(&[])), tmux.clone(), index_path.as_str(), SessionManagerOptions::default());
        let complete = manager.reattach().await.is_ok();
        rt::promise::after_microtasks(12).await;
        drain_session_index_writes(Some(&index_path)).await;
        assert_eq!(*tmux.killed.borrow(), Vec::<String>::new());
        (complete, manager.unclaimed_panes())
    };
    assert_eq!(boot().await, (false, vec!["pane".to_owned()]));
    // As if that daemon had ended before it wrote the new index.
    rt::fs::rm(&index_path, Default::default()).await.unwrap();
    assert_eq!(boot().await, (false, vec!["pane".to_owned()]));
    assert_eq!(boot().await, (true, vec!["pane".to_owned()]));
}

/// "tmux: a tab whose attach client ended while its pane runs on is attached again by the next input"
#[rt::test]
async fn a_tab_whose_attach_client_ended_is_attached_again_by_the_next_input() {
    let root = rt::testing::temp_dir("orquester-session-detached-");
    let tmux = fake_tmux();
    let manager = SessionManager::new(Rc::new(OneEntry::sh(&[])), tmux.clone(), root.join("sessions.json"), SessionManagerOptions::default());
    let id = manager.create(sh_in(&root)).await.unwrap().id;
    tmux.asked.promise().await;
    tmux.alive.borrow().resolve(Ok(true));
    rt::promise::after_microtasks(12).await;
    assert_eq!(manager.get(&id).unwrap().status, SessionStatus::Running);
    assert_eq!(*tmux.attached.borrow(), [id.clone()]);
    manager.input(&id, "x");
    assert_eq!(*tmux.attached.borrow(), [id.clone(), id]);
    manager.close_all();
    drain_session_index_writes(None).await;
}

/// "tmux: a tab and an unclaimed pane's account are kept while tmux cannot tell whether the session ended"
#[rt::test]
async fn a_tab_and_an_unclaimed_account_are_kept_while_tmux_cannot_tell() {
    let root = rt::testing::temp_dir("orquester-session-untold-");
    let index_path = root.write("sessions.json", "{");
    let tmux = Rc::new(FakeTmux {
        alive: RefCell::default(),
        asked: Deferred::new(),
        live: Some(vec!["pane".to_owned()]),
        refused: RefCell::default(),
        attached: RefCell::default(),
        killed: RefCell::default(),
    });
    tmux.alive.borrow().resolve(Err(Error::new("tmux has-session failed (1): ")));
    let options = SessionManagerOptions { all_account_ids: Some(Rc::new(|| vec!["acc-1".to_owned()])), ..Default::default() };
    let manager = SessionManager::new(Rc::new(OneEntry::sh(&[])), tmux.clone(), index_path.as_str(), options);
    assert!(manager.reattach().await.is_err());
    let id = manager.create(sh_in(&root)).await.unwrap().id;
    tmux.asked.promise().await;
    rt::promise::after_microtasks(12).await;
    assert_eq!(manager.get(&id).unwrap().status, SessionStatus::Running);
    manager.input(&id, "x");
    assert_eq!(*tmux.attached.borrow(), [id.clone(), id]);

    manager.release_ended_panes().await;
    assert!(manager.unclaimed_account_ids().contains("acc-1"));
    tmux.alive.replace(Deferred::new());
    tmux.alive.borrow().resolve(Ok(false));
    manager.release_ended_panes().await;
    assert!(manager.unclaimed_account_ids().is_empty());
    manager.close_all();
    drain_session_index_writes(None).await;
}

/// "tmux: the account of a pane that lost its record is held until the pane ends, and every account while it is unknown"
#[rt::test]
async fn the_account_of_a_pane_that_lost_its_record_is_held_until_it_ends() {
    let Some(server) = TmuxServer::new("orquester-session-unclaimed-") else { return };
    let index_path = server.root.join("sessions.json");
    let options = SessionManagerOptions {
        resolve_extra_env: Some(Rc::new(|_, ctx: SessionExtraEnvContext| {
            Box::pin(async move { Ok(ctx.account_id.map(|id| SessionExtraEnv { account_id: Some(id), ..Default::default() })) })
        })),
        all_account_ids: Some(Rc::new(|| vec!["acc-1".to_owned(), "acc-2".to_owned()])),
        ..Default::default()
    };
    let manager = |entry: OneEntry| SessionManager::new(Rc::new(entry), server.tmux.clone(), index_path.as_str(), options.clone());
    let shell = || OneEntry::sh(&["-c", "sleep 600"]);
    // The daemon after a restart that finds a corrupt index.
    let restarted = async || {
        drain_session_index_writes(None).await;
        rt::fs::sync::write_file(&index_path, "{").unwrap();
        let manager = manager(shell());
        assert!(manager.reattach().await.unwrap_err().is::<SessionsIndexUnreadableError>());
        manager
    };
    let live = |manager: &SessionManager| -> Vec<String> { manager.live_account_ids().into_iter().collect() };

    let before = manager(agent_entry());
    let pinned = before.create(under(&server.root, "acc-1")).await.unwrap();
    before.create(CreateSessionRequest { kind: RegistryKind::Agent, ..sh_in(&server.root) }).await.unwrap();
    let shells = manager(shell());
    shells.create(sh_in(&server.root)).await.unwrap();
    before.shutdown();

    let known = restarted().await;
    assert_eq!(known.unclaimed_panes().len(), 3);
    assert_eq!(live(&known), ["acc-1"], "neither a shell nor a System launch holds an account");
    known.release_ended_panes().await;
    assert_eq!(live(&known), ["acc-1"]);
    server.tmux.kill_session(&pinned.id).await;
    known.release_ended_panes().await;
    assert!(live(&known).is_empty());

    // An agent launched by a daemon that did not note the account.
    let older = NewSessionOptions {
        id: "older".to_owned(),
        cols: 80,
        rows: 24,
        cwd: server.root.path().to_owned(),
        env: Env::from([("ORQUESTER_SESSION_ID".to_owned(), "older".to_owned())]),
        bin: "sleep".to_owned(),
        args: vec!["600".to_owned()],
    };
    server.tmux.new_session(older).await.unwrap();
    let unknown = restarted().await;
    assert_eq!(live(&unknown), ["acc-1", "acc-2"]);
    drain_session_index_writes(None).await;
}
