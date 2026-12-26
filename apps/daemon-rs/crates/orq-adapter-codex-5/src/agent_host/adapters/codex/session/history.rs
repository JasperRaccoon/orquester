//! Port of apps/daemon/src/agent-host/adapters/codex/session.ts (lines 1071-1213, 2000-2045, 3441-3446): native compaction, the thread's own turns
//! and the rewind.
use super::CodexSession;
use orq_agent_host_boxes_1::agent_host::adapter::RollbackTarget;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ProviderSession, ThreadSnapshot};
use rt::{Promise, Result};
use std::rc::Rc;

/// `thread/turns/list` paging: 50 turns a page, 20 pages at most, a thousand turns, which bounds even a rewind's lookup of a turn it never finds.
const TURNS_PAGE_SIZE: i64 = 50;
const MAX_TURN_PAGES: usize = 20;

impl CodexSession {
    /// Native compaction (§4.1 `compaction: {type:"native"}`).
    ///
    /// The request returns `{}` immediately; completion is observed through the turn lifecycle, because compaction runs as a **whole extra turn**
    /// and `thread/compacted` never fires (fixtures README observation 8).
    pub fn compact(self: &Rc<Self>) -> Promise<Result<()>> {
        todo!()
    }

    /// Read the thread out of band (§4.1 `ThreadSnapshot`), oldest turn first.
    ///
    /// `thread/resume` hands back `turns: []` with `excludeTurns: true`, so history is hydrated through `thread/turns/list` (fixtures README obs.
    /// 17).
    pub fn read_thread(self: &Rc<Self>) -> Promise<Result<ThreadSnapshot>> {
        todo!()
    }

    /// Roll the conversation back (§5.5). `Some` when the rewind moved the session onto another provider thread (a legacy rollout's fork).
    ///
    /// Paginated threads use `thread/turns/list` → `thread/revert {beforeTurnId}` (fixtures README observation 7). Legacy rollouts refuse that
    /// endpoint and newer CLIs have removed `thread/rollback`, so fork them at the same id. `beforeTurnId` is the first turn that goes: "excluded
    /// from the replacement history, together with every later turn".
    ///
    /// With `target` that turn is the one the host NAMED, and `num_turns` is not consulted. The fold's turn ids are Codex's own (`turn/started`'s
    /// `turn.id` live, `thread/turns/list`'s on a replay), while `num_turns` is counted over the fold, so a thread whose own list is longer or
    /// shorter (compaction runs as a whole extra turn, observation 8; a resume replays only the newest page) would take a count-based cut in the
    /// wrong place without refusing. The list is paged newest-first only as far back as that turn, and an id it does not hold is a refusal, never a
    /// guess. Without `target` (a caller that predates it) the cut is the `num_turns`-th newest.
    ///
    /// Neither endpoint touches the working tree ("This only changes persisted conversation history"), so §5.5's checkpoint restore stays
    /// Orquester's job.
    pub fn rollback_thread(self: &Rc<Self>, num_turns: i64, target: Option<RollbackTarget>) -> Promise<Result<Option<ProviderSession>>> {
        todo!()
    }
}
