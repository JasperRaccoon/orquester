//! Port of apps/daemon/src/agent-host/index/turn-reference.ts
//!
//! Agent host: the turn a log line says it belongs to (design 2026-09-23 "thread index and lazy boot", §C).
//!
//! One rule, read in two places: the indexer grows a turn's byte range over a late line that names it (`indexer.rs`), and history planning
//! folds such a line out of a revert's cut when the turn it names survived the revert (`history_block_events` in the orchestrator).
use orq_api_agent_chat_13::api_pkg::agent_chat::DomainEvent;

/// The turn an event says it belongs to: an activity's or a message's `turn_id`, a checkpoint's `turn_id`. `None` for everything else (a
/// session change, a turn request, a revert) and for a line that names no turn. A body that does not read as its type is judged by the
/// raw payload, as TS does.
pub fn referenced_turn_id(event: &DomainEvent) -> Option<&str> {
    todo!()
}
