//! The edges `session-tools.test.ts` (ported in `orq-agent-host-2`) leaves out; the answers are the TS module's.
use super::*;

fn owned(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// Every unit outside `[a-zA-Z0-9_-]` is one `_`, so an emoji is two; rules that come out alike are one, and ours is never denied.
#[test]
fn a_denied_servers_rule_is_its_name_as_claude_spells_it() {
    assert_eq!(
        claude_disallowed_tools(&owned(&["orquester", "my srv", "my.srv", "é😀", "ok-1_a"])),
        ["mcp__my_srv", "mcp_____", "mcp__ok-1_a"]
    );
}

#[test]
fn a_user_server_named_as_ours_is_always_denied_first() {
    let denied = claude_denied_mcp_servers(&owned(&["b", "orquester", "b", "a"]));
    assert_eq!(json::stringify(&denied), r#"[{"serverName":"orquester"},{"serverName":"b"},{"serverName":"a"}]"#);
}

/// Several applies at once all wait for the same `tools/list`; one that comes too late wakes nobody.
#[rt::test(paused)]
async fn one_list_wakes_every_waiter_and_a_late_one_none() {
    let waiters: Rc<ListWaiters> = Rc::default();
    let (first, second) = (waiters.relisted(), waiters.relisted());
    waiters.wake();
    assert!(first.await && second.await);
    assert!(!waiters.relisted().await, "nobody listed in time");
    assert!(waiters.0.borrow().is_empty());
    waiters.wake();
}
