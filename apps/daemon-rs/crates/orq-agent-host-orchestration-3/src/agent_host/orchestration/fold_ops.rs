//! Port of apps/daemon/src/agent-host/orchestration/fold-ops.ts
//!
//! Fold durable events without starving the host health probe (design invariant 7).
use orq_api_agent_chat_13::api_pkg::agent_chat::{DomainEvent, ThreadFoldState, apply_domain_event};
use std::rc::Rc;

const FOLD_CHUNK_SIZE: usize = 500;

/// Apply the shared reducer in log order, yielding to the loop between bounded chunks.
pub async fn apply_events_chunked(state: ThreadFoldState, events: &[Rc<DomainEvent>]) -> ThreadFoldState {
    let mut next = state;
    for (index, event) in events.iter().enumerate() {
        if index > 0 && index % FOLD_CHUNK_SIZE == 0 {
            rt::promise::tick().await;
        }
        next = apply_domain_event(next, event);
    }
    next
}
