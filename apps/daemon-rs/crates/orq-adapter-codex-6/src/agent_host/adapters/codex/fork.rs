//! Port of apps/daemon/src/agent-host/adapters/codex/fork.ts
//!
//! Codex adapter: forking a conversation into ANOTHER thread (thread lineage, spec 2026-10-14 §6).
//!
//! Native: app-server `thread/fork {threadId, lastTurnId}` (`generated`'s `v2/ThreadForkParams`: "Optional last turn id to fork through,
//! inclusive … The referenced turn cannot be in progress"). It reads the source's rollout from disk, so it needs no live session of the source
//! and never touches one: a short-lived `codex app-server` under the source's `CODEX_HOME` asks for the fork and is killed, exactly as a probe is.
//!
//! Verified against codex-cli 0.159.0: the forked rollout is on disk when that process exits, a NEW process resumes it by id, and the fork
//! keeps the source's turn ids through `lastTurnId`, inclusive.
//!
//! Beside a LIVE parent (its own app-server running a turn) this is safe, because the fork only READS the source's append-only rollout and
//! writes a new one, and `lastTurnId` names a settled turn (the host refuses an unsettled one), so every line the fork needs is complete; a torn
//! trailing line the parent is still writing lies past it and is skipped. `deferGoalContinuation` keeps a goal the parent is continuing from
//! starting a turn inside this throwaway process. Should the fork fail anyway, the host falls back to the transcript handoff.
//!
//! No MCP server runs in it (§12.1): no turn ever does, so every server the thread's effective config defines (`config/read` with the cwd) is
//! switched off in the fork's own `config`. The override is NOT persisted: the child's own session, resumed later, loads its servers (and its
//! denials) as any resume does. A config that cannot be read leaves the fork as it was (logged).
use orq_agent_host_boxes_1::agent_host::adapter::AdapterLogger;
use orq_agent_host_boxes_1::agent_host::boxes::BoxSpawnFn;
use rt::{Env, Result};
use serde_json::Value;
use std::rc::Rc;

/// The refusal of a thread without a provider conversation or a kept turn.
pub const CODEX_FORK_NO_THREAD: &str = "Codex has no saved conversation for this thread yet, so there is nothing to fork.";

/// The Codex thread a source cursor names, or `None` for a cursor that does not read (§4.1).
pub fn codex_thread_id_of(cursor: Option<&Value>) -> Option<String> {
    todo!()
}

/// [`fork_codex_thread`]'s input.
#[derive(Clone)]
pub struct ForkCodexThreadInput {
    pub bin: String,
    /// The complete child env, the SOURCE's `CODEX_HOME` included.
    pub env: Env,
    pub cwd: String,
    /// The source's Codex thread id.
    pub source_codex_thread_id: String,
    /// The last turn the fork keeps, inclusive.
    pub last_turn_id: String,
    pub logger: Rc<dyn AdapterLogger>,
    /// How the child is started (a box's `spawn_fn`, a test's); `None`: `spawn_provider_child`.
    pub spawn: Option<BoxSpawnFn>,
}

/// Fork the source thread through `last_turn_id` and answer the new Codex thread id.
pub async fn fork_codex_thread(input: ForkCodexThreadInput) -> Result<String> {
    todo!()
}
