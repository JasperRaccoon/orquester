//! Port of apps/daemon/src/agent-host/adapters/claude/local-process.ts
//!
//! Claude adapter: the Agent SDK's `spawnClaudeCodeProcess` hook for a local session: the CLI the SDK would spawn, started through
//! the host-death lifeline (`support/lifeline.rs`) in a process group of its own.
//!
//! Without it the SDK spawns the CLI in the host's own process group, and a CLI whose host died finishes its turn after its pipes
//! close, beside the turn the next host resumes.
//!
//! Three things the SDK's own spawn did are kept here:
//! - stderr: the SDK never reads it from a custom spawner, so it is handed to the session's `stderr` callback (the §3.1 capture);
//! - `exit` waits for stderr to close, at most `EXIT_AFTER_STDERR_MS` (the SDK's `sdk-exit-after-stderr-drained`), so the CLI's last
//!   fatal line reaches the capture before the session handles the end of its stream;
//! - the abort `signal`, passed to `spawn` exactly as the SDK passes it.
//!
//! `kill()` signals the CLI alone; the group is stopped by the lifeline only when the host is gone. Windows has no lifeline: there
//! the option is not set and the SDK spawns as it always did.
use claude_sdk::{OnStderr, SpawnClaudeCodeProcess};

/// How long `exit` may wait for stderr to close: the SDK's own spawner's cap (0.3.278).
const EXIT_AFTER_STDERR_MS: i64 = 200;

/// The hook for one session, or `None` where the lifeline does not apply. `stderr` receives the CLI's stderr as text. The process it
/// answers has the CLI's pid (the lifeline wrapper exec'd into it) in [`claude_sdk::SpawnedProcess::pid`].
pub fn claude_lifeline_spawner(stderr: OnStderr) -> Option<SpawnClaudeCodeProcess> {
    todo!()
}
