//! Port of apps/daemon/src/agent-chat/waits.ts
//!
//! The wait registry (unified MCP design 2026-10-15 §8.6): who waits on whom right now, in this daemon: every blocking wait of a
//! chat on another chat (`send_message` with `reply: "wait"`, `wait_for_session`, the reply-subscription waiter, an old host's
//! `thread_send {wait}` alias). A wait that would close a cycle (the target is itself waiting, directly or through others, on the
//! caller) is refused at once (`WAIT_CYCLE`) instead of both sides sitting out their timeouts. Project-blind: a cycle across
//! projects is a cycle.
use indexmap::IndexMap;
use orq_api_agent_chat_13::api_pkg::agent_chat::WAIT_CYCLE;
use orq_mcp_1::mcp::errors::ToolError;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::future::Future;

thread_local! {
    /// waiter → targets, counted (one chat may wait on one target more than once at a time).
    static ACTIVE_WAITS: RefCell<IndexMap<String, IndexMap<String, usize>>> = RefCell::default();
}

/// Whether `from` waits on `to`, directly or through others.
pub fn waits_on(from: &str, to: &str) -> bool {
    ACTIVE_WAITS.with_borrow(|waits| {
        let mut seen: HashSet<&str> = HashSet::new();
        let mut stack = vec![from];
        while let Some(current) = stack.pop() {
            if current == to {
                return true;
            }
            if !seen.insert(current) {
                continue;
            }
            stack.extend(waits.get(current).into_iter().flat_map(|targets| targets.keys().map(String::as_str)));
        }
        false
    })
}

/// The refusal of a wait that would close a cycle.
pub fn wait_cycle_error(target: &str) -> ToolError {
    ToolError::new(
        WAIT_CYCLE,
        format!(
            "Chat \"{target}\" is itself waiting on this chat, so waiting on it would only run out the clock. Answer it (finish your turn), or read it with read_transcript."
        ),
    )
}

/// Register `waiter` as waiting on `target` for the life of `run`, after refusing a wait that would close a cycle. The check and
/// the registration happen in one synchronous step, before `run` is called.
pub async fn as_waiter<T, F: Future<Output = rt::Result<T>>>(waiter: &str, target: &str, run: impl FnOnce() -> F) -> rt::Result<T> {
    let _wait = register_wait(waiter, target)?;
    run().await
}

/// The synchronous half of [`as_waiter`]: refuse a cycle (a `WAIT_CYCLE` [`ToolError`]) or register the wait, and return its
/// release.
pub fn register_wait(waiter: &str, target: &str) -> rt::Result<WaitRelease> {
    if waits_on(target, waiter) {
        return Err(wait_cycle_error(target).into());
    }
    ACTIVE_WAITS.with_borrow_mut(|waits| *waits.entry(waiter.to_owned()).or_default().entry(target.to_owned()).or_default() += 1);
    Ok(WaitRelease { waiter: waiter.to_owned(), target: target.to_owned(), released: Cell::new(false) })
}

/// A registered wait, held until [`WaitRelease::release`] (idempotent) or its drop, so a cancelled future leaves no wait behind.
#[must_use = "dropping it releases the wait"]
#[derive(Debug)]
pub struct WaitRelease {
    waiter: String,
    target: String,
    released: Cell<bool>,
}
impl WaitRelease {
    /// End the wait; a second call does nothing.
    pub fn release(&self) {
        if self.released.replace(true) {
            return;
        }
        ACTIVE_WAITS.with_borrow_mut(|waits| {
            let Some(targets) = waits.get_mut(&self.waiter) else { return };
            match targets.get_mut(&self.target) {
                Some(count) if *count > 1 => *count -= 1,
                _ => {
                    targets.shift_remove(&self.target);
                }
            }
            if targets.is_empty() {
                waits.shift_remove(&self.waiter);
            }
        });
    }
}
impl Drop for WaitRelease {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
#[path = "waits_test.rs"]
mod waits_test;
