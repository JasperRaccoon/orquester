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
