//! Port of packages/api/src/agent-chat/interaction-mode.ts
//!
//! A thread's CURRENT interaction mode (default / plan), as every daemon-side turn sender needs it: a turn caused in the
//! thread (a merge back) must keep the thread in the mode it is in (the host takes a missing mode as "default", which
//! would flip a planning thread out of plan mode), and a session tool's turn policy must see a caller that plans.
//!
//! The mode is the running turn's (else the latest unsettled one's, else the latest turn's), as the turn recorded it when
//! it started, unless a user message steered that turn since: a message that records its own `interactionMode` (the host
//! stamps it on every steer) is the latest word. A turn that recorded no mode and was never steered (a provider-started
//! continuation, an older log) reads as the latest earlier turn that did.
//!
//! TS's structural `snap` is passed as the parts read off it, so a snapshot and a live fold both lend theirs:
//! `current_interaction_mode(snap.head.session.active_turn_id.as_deref(), &snap.turns, &snap.items)`.

use super::thread::{ThreadItem, Turn};
use orq_api_agent_chat_3::api_pkg::agent_chat::adapter_types::InteractionMode;

/// The thread's current mode; `Default` when nothing recorded one.
pub fn current_interaction_mode(_active_turn_id: Option<&str>, _turns: &[Turn], _items: &[ThreadItem]) -> InteractionMode {
    todo!()
}

/// The thread's running turn as every daemon-side reader picks it: the active turn, else the latest unsettled one, else
/// the latest: the turn [`current_interaction_mode`] reads and whose `caused_by` a session tool's call continues (§8.4).
/// `None` for a thread with no turn.
pub fn running_turn_of<'t>(_active_turn_id: Option<&str>, _turns: &'t [Turn]) -> Option<&'t Turn> {
    todo!()
}
