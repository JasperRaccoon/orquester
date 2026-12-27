//! Port of packages/api/src/agent-chat/message-liveness.ts
//!
//! Whether a message is still being written (spec §5.1, §7.3): one rule for every reader that shows it.
//!
//! A message's `streaming` flag is the log's last word on it, and the log can say `true` for good:
//!
//! - a subagent's words that rode no turn were never closed until ingestion learned to settle them on their own completion
//!   (`handle_turnless_completion`);
//! - a host that is killed closes nothing it was streaming, and the next host's first load does not close it either
//!   (`leftover_work`): every `thread.message-sent` moves the message's span in the thread index to its line, so a settle
//!   appended at the end of the log would stretch an old message over everything after it.
//!
//! So the flag is never read on its own. A message reads as streaming ([`is_message_streaming`]) only while something can still
//! be writing it: its flag says so, the session is live ([`is_session_live`](super::fold::is_session_live)), and either it
//! belongs to the turn the session is running or its owner (`agent_id`) is an agent the roster shows active. Otherwise it reads
//! as settled. A turnless message nobody owns therefore never reads as streaming.
//!
//! Pure and read-side: the fold keeps the flag as the log wrote it. What renders or reports liveness goes through here; what
//! merges a stream (the fold, ingestion, the index) keeps reading the flag.

use super::fold::{ThreadFoldState, is_session_live};
use indexmap::IndexSet;
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{
    ACTIVE_SUBAGENT_STATUSES, RuntimeSubagent, ThreadMessageItem, ThreadSessionState, ThreadSnapshotPayload,
};
use std::rc::Rc;
use std::sync::LazyLock;

/// What decides whether a flagged message can still be streaming. `Default` is [`NOTHING_STREAMS`].
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct MessageStreamingContext {
    /// A provider process is attached: `starting`, `ready` or `running` ([`is_session_live`](super::fold::is_session_live)).
    pub session_live: bool,
    /// The turn the session is running (the head's `session.active_turn_id`), or `None`.
    pub active_turn_id: Option<String>,
    /// The roster's agents still at work: `pending`, `running` or `waiting` (`ACTIVE_SUBAGENT_STATUSES`).
    pub active_agent_ids: IndexSet<String>,
}

/// The context with no live session: nothing reads as streaming. What a reader falls back to when it was handed no thread to
/// ask.
pub static NOTHING_STREAMS: LazyLock<MessageStreamingContext> = LazyLock::new(MessageStreamingContext::default);

/// What the context is read from: a fold state and a snapshot both are one.
pub trait MessageStreamingSource {
    /// The head's session block; `None` without a head.
    fn session(&self) -> Option<&ThreadSessionState>;
    /// The roster rows.
    fn roster(&self) -> &[Rc<RuntimeSubagent>];
}

impl MessageStreamingSource for ThreadFoldState {
    fn session(&self) -> Option<&ThreadSessionState> {
        self.head.as_ref().map(|head| &head.session)
    }
    fn roster(&self) -> &[Rc<RuntimeSubagent>] {
        &self.roster
    }
}

impl MessageStreamingSource for ThreadSnapshotPayload {
    fn session(&self) -> Option<&ThreadSessionState> {
        Some(&self.head.session)
    }
    fn roster(&self) -> &[Rc<RuntimeSubagent>] {
        &self.roster
    }
}

/// The context of a thread as `state` has it. TS caches it per roster array so the GUI can compare contexts by identity; a
/// context is a function of the roster and two session fields alone, so here it is a plain value.
pub fn message_streaming_context(state: &(impl MessageStreamingSource + ?Sized)) -> MessageStreamingContext {
    let session = state.session();
    MessageStreamingContext {
        session_live: is_session_live(session.map(|session| session.status)),
        active_turn_id: session.and_then(|session| session.active_turn_id.clone()),
        active_agent_ids: active_agent_ids_of(state.roster()),
    }
}

fn active_agent_ids_of(roster: &[Rc<RuntimeSubagent>]) -> IndexSet<String> {
    roster.iter().filter(|agent| ACTIVE_SUBAGENT_STATUSES.contains(&agent.status)).map(|agent| agent.id.clone()).collect()
}

/// Whether `message` reads as streaming: its flag says so, the session is live, and it belongs to the running turn or to an
/// agent still at work. Everything else (a stream a dead host left, an agent's words after it settled, a turn that ended
/// without closing its answer) reads as settled. Reads only `streaming`, `turn_id` and `agent_id`.
pub fn is_message_streaming(message: &ThreadMessageItem, context: &MessageStreamingContext) -> bool {
    if !message.streaming || !context.session_live {
        return false;
    }
    if message.turn_id.is_some() && message.turn_id == context.active_turn_id {
        return true;
    }
    message.agent_id.as_ref().is_some_and(|agent_id| context.active_agent_ids.contains(agent_id))
}

#[cfg(test)]
#[path = "message_liveness_test.rs"]
mod message_liveness_test;
