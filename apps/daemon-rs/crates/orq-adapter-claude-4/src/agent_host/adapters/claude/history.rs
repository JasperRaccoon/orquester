//! Port of apps/daemon/src/agent-host/adapters/claude/history.ts
//!
//! Claude adapter: reading and forking native history (spec §4.5).
//!
//! `get_session_messages` / `fork_session` read the process env for `CLAUDE_CONFIG_DIR`, so they are run **in a child process**
//! (`history_worker.rs`) whenever the thread's account home differs from the host's own; otherwise one thread's rollback would read another
//! account's transcripts. Forks always run in the worker: the SDK parses and rewrites even very large transcripts.
//!
//! Every wait on that child has a deadline (§3.1); an expired one kills it.
use super::deps::ClaudeSpawnFn;
use super::fork::{ClaudeForkRequest, ClaudeForkResult};
use super::rollback::ClaudeHistoryMessage;
use async_trait::async_trait;
use rt::{Env, Result};
use std::rc::Rc;

/// What [`ClaudeHistoryReader::fork`] gives: the new session's id.
pub use claude_sdk::ForkSessionResult;

/// A bounded window for one history read or fork.
const HISTORY_DEADLINE_MS: i64 = 30_000;

/// [`ClaudeHistoryReader::read_messages`]'s argument.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaudeHistoryReadInput {
    pub session_id: String,
    pub cwd: Option<String>,
}

/// [`ClaudeHistoryReader::fork`]'s argument.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaudeHistoryForkInput {
    pub session_id: String,
    /// The last message the fork keeps.
    pub up_to_message_id: String,
    pub cwd: Option<String>,
}

/// The native history of one account: [`create_claude_history_reader`]'s, the worker's own, or a test's.
#[async_trait(?Send)]
pub trait ClaudeHistoryReader {
    /// One local worker can do the whole operation on one snapshot. `None` when this reader cannot (no transcript found, or it has no such
    /// operation: the default): the caller then reads, plans and forks itself.
    async fn fork_at_turn(&self, _input: &ClaudeForkRequest) -> Result<Option<ClaudeForkResult>> {
        Ok(None)
    }
    /// The conversation in order, system rows included; empty when there is no such session.
    async fn read_messages(&self, input: ClaudeHistoryReadInput) -> Result<Vec<ClaudeHistoryMessage>>;
    /// Copies the session up to a message into a new one.
    async fn fork(&self, input: ClaudeHistoryForkInput) -> Result<ForkSessionResult>;
}

/// [`create_claude_history_reader`]'s argument.
#[derive(Clone)]
pub struct ClaudeHistoryReaderOptions {
    /// The complete child env; carries this thread's `CLAUDE_CONFIG_DIR`.
    pub env: Env,
    /// Where a spawned worker runs.
    pub cwd: String,
    /// The process env's `CLAUDE_CONFIG_DIR` at host start, to decide in-process vs child.
    pub host_config_dir: Option<String>,
    /// Overridden in tests; `spawn_provider_child` when `None`.
    pub spawn: Option<ClaudeSpawnFn>,
    /// The binary that runs the worker ([`super::deps::ClaudeAdapterDeps::node_path`]); this one when `None`.
    pub node_path: Option<String>,
}

/// The reader of one account's transcripts.
pub fn create_claude_history_reader(options: ClaudeHistoryReaderOptions) -> Rc<dyn ClaudeHistoryReader> {
    todo!()
}
