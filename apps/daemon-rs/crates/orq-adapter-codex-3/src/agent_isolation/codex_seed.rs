//! Port of apps/daemon/src/agent-isolation/codex-seed.ts
//!
//! Agent isolation: seeding a prepared `CODEX_HOME`'s state DB before its `sessions/` is linked to the shared one (spec §6.2
//! "Index seeding").
//!
//! A fresh home's state DB backfills from every rollout under `sessions/` (tens of seconds to minutes on a large history), and the
//! app server answers nothing meanwhile. Seeding starts `codex app-server` once against an EMPTY real `sessions/` directory, waits
//! for `initialize` (the DB file exists by the time it answers: observed with codex-cli 0.159.0), stops it, and only then replaces
//! `sessions/` with the symlink. Later starts never rescan, and old threads resume through Codex's filename fallback.
//!
//! The transport is the chat adapter's (`spawn_provider_child`, `CodexPeer`, `with_deadline`) with the same `initialize` /
//! `initialized` handshake.
use rt::{Env, Promise, Result};
use serde::{Deserialize, Serialize};

/// The state DB codex-cli 0.159.0 creates in `CODEX_HOME` (the number is the DB format generation; a Codex upgrade that changes it
/// leaves the file missing, and [`codex_state_db_present`] tells the caller to re-seed).
pub const CODEX_STATE_DB_FILE: &str = "state_5.sqlite";

/// What [`seed_codex_home`] needs.
#[derive(Clone, Debug, Default)]
pub struct SeedCodexHomeOptions {
    /// The prepared profile home (it must exist).
    pub codex_home: String,
    /// What `<codexHome>/sessions` will link to: the account home's `sessions/`.
    pub sessions_target: String,
    /// Absolute path to the `codex` binary.
    pub codex_bin: String,
    /// The child's complete environment (PATH, HOME, …); `CODEX_HOME` is set here.
    pub env: Env,
    /// Deadline for spawn → `initialize` reply (default 30 s).
    pub timeout_ms: Option<i64>,
    /// Arguments to `codex_bin`; `["app-server"]` unless a test runs a fake.
    pub args: Option<Vec<String>>,
    /// How long the child may take to exit after stdin EOF before it is killed (default 5 s).
    pub exit_grace_ms: Option<i64>,
}

/// What [`seed_codex_home`] did: `{"action": "none" | "linked" | "seeded"}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
pub enum SeedCodexHomeResult {
    /// `sessions/` already linked to `sessions_target` and the state DB present: nothing done.
    None,
    /// The DB was present; only the link was created or retargeted.
    Linked,
    /// `codex app-server` ran through `initialize` on an empty `sessions/`, then the link was made.
    Seeded,
}

/// Whether `<codex_home>/state_5.sqlite` exists (see [`CODEX_STATE_DB_FILE`]).
pub async fn codex_state_db_present(codex_home: &str) -> bool {
    rt::fs::lstat(&rt::path::join(&[codex_home, CODEX_STATE_DB_FILE])).await.is_ok_and(|st| st.is_file())
}

/// Makes `<codex_home>/sessions` a symlink to `sessions_target` with the state DB already built, seeding it first when needed (see
/// the module header). Idempotent; concurrent calls for the same home share one run. Fails, naming the problem, when Codex cannot
/// be started, does not answer in time, or answers without creating the expected DB; `sessions/` is then left an empty real
/// directory, so the next call seeds again. A non-empty real `sessions/` directory is never deleted: that fails too.
pub fn seed_codex_home(options: SeedCodexHomeOptions) -> Promise<Result<SeedCodexHomeResult>> {
    let _ = options;
    todo!()
}
