//! Port of apps/daemon/src/agent-host/store/head.ts
//!
//! The head arms of the fold, kept as a standalone projection (spec §5.1).
//!
//! `meta.json` exists so boot never replays from zero, which means the store has to be able to advance the head on its own, once every 50
//! events, WITHOUT carrying the whole timeline in memory beside the fold.
//!
//! **These are the same arms as `apply_domain_event` in `@orquester/api`, and they are kept in step by hand.** The fold stays authoritative:
//! `ThreadStore::save_head` overwrites whatever this tracked, which is also how `continueAfterRestart` (§3.3) survives. It has no domain
//! event, so it only ever reaches disk through an explicit `save_head`, and this projection carries the field forward untouched.
use orq_api_agent_chat_13::api_pkg::agent_chat::{DomainEvent, ThreadHead};

/// Advance the head by one event, stamping `seq` and `updated_at` even when the event changes no other head fields. `None` until a thread is
/// created.
pub fn apply_event_to_head(head: Option<ThreadHead>, event: &DomainEvent) -> Option<ThreadHead> {
    let _ = (head, event);
    todo!()
}
