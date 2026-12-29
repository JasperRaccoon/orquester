//! Port of apps/daemon/src/sessions-activity.test.ts
use super::session_initial_command_test::{OneEntry, sh_in};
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
    alive: Deferred<bool>,
    asked: Deferred<()>,
}
#[async_trait(?Send)]
impl SessionTmux for FakeTmux {
    async fn new_session(&self, _opts: NewSessionOptions) -> Result<()> {
        Ok(())
    }
    fn attach_args(&self, _id: &str) -> Vec<String> {
        vec!["-V".to_owned()]
    }
    async fn capture_pane(&self, _id: &str) -> String {
        String::new()
    }
    async fn has_session(&self, _id: &str) -> bool {
        self.asked.resolve(());
        self.alive.promise().await
    }
    async fn list_sessions(&self) -> Vec<String> {
        vec![]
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
    async fn kill_session(&self, _id: &str) {}
}
fn fake_tmux() -> Rc<FakeTmux> {
    Rc::new(FakeTmux { alive: Deferred::new(), asked: Deferred::new() })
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
    tmux.alive.resolve(false);
    rt::promise::after_microtasks(12).await;
    assert_eq!(*events.borrow(), ["closed"]);
    drain_session_index_writes(None).await;
}
