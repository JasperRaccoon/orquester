//! Port of apps/daemon/src/agent-chat/waits.test.ts
//!
//! The wait registry (unified MCP design 2026-10-15 §8.6): a wait that would close a cycle is refused at once, whatever project
//! the chats are in; waits are counted and released.
use super::*;
use rt::promise::Deferred;

fn is_cycle<T>(result: rt::Result<T>) -> bool {
    result.is_err_and(|error| error.downcast_ref::<ToolError>().is_some_and(|e| e.code == "WAIT_CYCLE"))
}

#[rt::test]
async fn refuses_a_direct_and_an_indirect_cycle_at_once_and_forgets_a_wait_once_it_ends() {
    let release_ab = Deferred::<()>::new();
    let held = release_ab.promise();
    let ab = rt::spawn(as_waiter("a", "b", move || async move {
        held.await;
        Ok(())
    }));
    assert!(waits_on("a", "b"));
    assert!(is_cycle(as_waiter("b", "a", || async { Ok("never") }).await));
    let release = register_wait("b", "c").unwrap();
    assert!(is_cycle(register_wait("c", "a")), "c → a would close a → b → c → a");
    release.release();
    release.release();
    assert!(!waits_on("b", "c"), "a release is idempotent");
    release_ab.resolve(());
    ab.await.unwrap();
    assert!(!waits_on("a", "b"));
    assert_eq!(as_waiter("b", "a", || async { Ok("now fine") }).await.unwrap(), "now fine");
}

#[rt::test]
async fn counts_two_waits_on_one_target_the_first_ending_keeps_the_second_registered() {
    let one = register_wait("x", "y").unwrap();
    let two = register_wait("x", "y").unwrap();
    one.release();
    assert!(waits_on("x", "y"));
    assert!(is_cycle(register_wait("y", "x")));
    two.release();
    assert!(!waits_on("x", "y"));
}
