//! Port of apps/daemon/src/agent-host/adapters/claude/project-history.ts
//!
//! Claude adapter: projecting the native transcript into §4.2 events.
//!
//! A resume replays **nothing** onto the message stream: the model answers from the loaded history, but not one `user` or `assistant` frame
//! crosses `query()` first (fixtures/claude README observation 8, `replayUuids: []`). So a resumed thread's timeline is rebuilt from the
//! provider's own transcript, read out-of-band by the history worker, rather than from the stream.
//!
//! Pure and synchronous: the reading already happened in `read_thread`. Every event carries `raw.source = HISTORICAL_RAW_SOURCE`, because a
//! consumer must be able to tell "this already happened" from a live frame.
//!
//! The shapes accepted are the two this adapter produces:
//! - a live turn's item: a bare message body, `{role, content}`; and
//! - a native transcript row: `{type, uuid, message}` as `getSessionMessages` returns it.
use orq_agent_host_boxes_1::agent_host::adapter::{Clock, IdGen};
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeEvent, ThreadSnapshot};
use std::rc::Rc;

/// Keeps one historical row's `detail` to a sane size for a timeline row.
const MAX_DETAIL_CHARS: usize = 400;

/// What stamps the projected events: the adapter context's own, so a test can make both deterministic.
#[derive(Clone)]
pub struct ProjectHistoryDeps {
    pub clock: Rc<dyn Clock>,
    pub ids: Rc<dyn IdGen>,
}

/// Project one snapshot. One `turn.started` / `turn.completed` pair per turn, and one `item.completed` per message, reasoning block and tool
/// call.
pub fn project_claude_history(snapshot: &ThreadSnapshot, deps: &ProjectHistoryDeps) -> Vec<RuntimeEvent> {
    todo!()
}
