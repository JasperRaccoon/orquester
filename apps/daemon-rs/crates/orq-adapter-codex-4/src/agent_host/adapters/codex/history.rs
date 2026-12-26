//! Port of apps/daemon/src/agent-host/adapters/codex/history.ts
//!
//! Codex adapter: projecting a resumed thread's native history into runtime events (spec §4.5 "`readThread` must read the provider's native
//! history out-of-band"; §7.3 renders it; E2E finding E6).
//!
//! A resumed thread's timeline is otherwise empty: `thread/resume` hands back `turns: []` by design and the conversation is re-hydrated
//! through `thread/turns/list` (fixtures README obs. 17). That hydration produces `ThreadSnapshot`, which is opaque by contract: only the
//! adapter that made it knows how to read it, so the translation belongs here.
//!
//! **These events describe the past.** They carry the historical `raw.source` so nothing downstream mistakes a replayed row for live
//! traffic: no token usage is claimed (`unavailable`: the provider reports none per turn, and inventing one would double-count the thread),
//! and every turn is already settled.
use super::normalise::RuntimeEventDraft;
use orq_api_agent_chat_13::api_pkg::agent_chat::ThreadSnapshot;

/// Project one `readThread` result into the events §7.3 renders.
///
/// Per turn, in order: `turn.started`, one `item.completed` per message or tool-lifecycle item, then `turn.completed {state:"completed"}`.
/// Turns arrive oldest-first (that is what `readThread` guarantees), so the emitted sequence reads top-to-bottom like the original
/// conversation.
pub fn project_codex_history(snapshot: &ThreadSnapshot) -> Vec<RuntimeEventDraft> {
    todo!()
}
