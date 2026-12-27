//! Port of apps/daemon/src/agent-host/adapters/claude/deps.ts
//!
//! Claude adapter: the injectable seam (spec §9 "runtime-level tests").
//!
//! The Claude transport is the Agent SDK's `query()`, so the analogue of the other adapters' scripted mock peer is an injected `query`.
//! Production wires the real SDK; the lifecycle tests wire a scripted fake that speaks the same `Query` surface: the real adapter, the real
//! normaliser and the real supervision run either way.
//!
//! `spawn` is the same seam for the `--version` probe and the history worker, both of which are genuine child processes through
//! `support/spawn.rs`.
use claude_sdk::{Query, QueryParams};
use orq_agent_host_session_tools_1::agent_host::support::spawn::{ProviderChild, SpawnProviderChildOptions, spawn_provider_child};
use rt::Result;
use std::rc::Rc;

/// The SDK's `query`. `Err` is what it throws at the call.
pub type ClaudeQueryFactory = Rc<dyn Fn(QueryParams) -> Result<Rc<dyn Query>>>;

/// `typeof spawnProviderChild`. The same type as `boxes::BoxSpawnFn`.
pub type ClaudeSpawnFn = Rc<dyn Fn(SpawnProviderChildOptions) -> Result<Rc<ProviderChild>>>;

/// What the adapter reaches the CLI through. Each field clones on its own: a function that needs one takes one.
#[derive(Clone)]
pub struct ClaudeAdapterDeps {
    pub query: ClaudeQueryFactory,
    pub spawn: ClaudeSpawnFn,
    /// The process env's `CLAUDE_CONFIG_DIR`, read once at host start.
    pub host_config_dir: Option<String>,
    /// The binary that runs the history worker: `<node_path> claude-history-worker <method> <sessionId> <json>`. TS runs the `.mjs` with
    /// node; here it is a subcommand of the daemon's own binary ([`super::history_worker::CLAUDE_HISTORY_WORKER_COMMAND`]).
    pub node_path: String,
}

/// A `/compact` turn is an ordinary turn that can legitimately take minutes on a long thread (the capture measured 10.3 s on a small one), so
/// it gets its own window rather than the cancel one. It is still bounded, because an unbounded wait latches the host's `compacting` flag and
/// silently queues every later message (§3.1 "every step that waits on a child has a deadline").
pub const CLAUDE_COMPACT_DEADLINE_MS: i64 = 10 * 60_000;

/// `get_context_usage(Some("summary"))` is answered from the last response's usage and local estimates, with no token-count API call, and
/// measured 650 ms in the capture (fixtures/claude README observation 25). It is a *refresh of a display*, so an expiry is simply "no better
/// number this time", never a turn failure.
pub const CLAUDE_CONTEXT_USAGE_DEADLINE_MS: i64 = 5_000;

/// Production's: the real SDK, real children, this process's `CLAUDE_CONFIG_DIR` and binary.
pub fn default_claude_adapter_deps() -> ClaudeAdapterDeps {
    ClaudeAdapterDeps {
        query: Rc::new(claude_sdk::query),
        spawn: Rc::new(spawn_provider_child),
        host_config_dir: rt::env::get("CLAUDE_CONFIG_DIR"),
        node_path: rt::process::exec_path(),
    }
}
