//! Port of apps/daemon/src/agent-host/orchestration/liveness.ts
//!
//! Agent host: the background-liveness registry (spec §3.1, §6.4).
//!
//! Ported from T3 Code (MIT): `apps/server/src/orchestration/ThreadBackgroundLiveness.ts`.
//!
//! Subagent fleets, background shells and watch loops keep running inside the provider process after the turn that launched them has
//! settled. This is what stops a thread reading `idle` with a "finished" attention stamp (and firing a push) while an agent is still working
//! in it, and what a deploy's drain-restart waits on: a restart kills every one of them.
//!
//! In memory only, on purpose: after a host restart the registry is empty, which is correct, because orphaned background work is not live.
//!
//! **A row is live until its work ends, never until it falls silent.** A task leaves on its own terminal row, when its provider process goes
//! (`session.exited`), or when the adapter that owns it says its work is gone ([`TaskLivenessProbe`]: Claude's own live-task set, which the
//! CLI's level signal keeps; a Grok shell's own process, by its pid). Silence proves nothing: a test suite with its output sent to a file
//! runs for twenty minutes without a line. Only a task whose adapter can answer nothing about it (no probe, or an answer of `None`) is
//! bounded by time, and generously ([`UNCHECKED_BACKGROUND_TTL_MS`]), as the guard against a provider that never reports an end. An agent
//! row that carries its own `liveness_ttl_ms` (Grok's subagents, which run inside the CLI and report a heartbeat about every ten seconds)
//! keeps that bound while its adapter cannot answer for it.
use super::runtime_seams::Clock;
use orq_agent_host_1::agent_host::services::{LivenessRegistry, TaskLivenessProbe};
use std::rc::Rc;

/// How long a watch loop or shell whose adapter cannot say whether it still runs ([`TaskLivenessProbe`] answers `None`) counts as live after
/// its last transition. Long on purpose: it only guards against a provider that never reports an end, and a shorter bound killed real work.
#[allow(dead_code)]
const UNCHECKED_BACKGROUND_TTL_MS: i64 = 6 * 60 * 60_000;

/// *T3: `ThreadBackgroundLiveness.ts:35-41`.*
#[allow(dead_code)]
const TERMINAL_STATUSES: &[&str] = &["completed", "failed", "stopped", "cancelled", "interrupted"];

/// What [`create_liveness_registry`] runs on; the default is production's.
#[derive(Clone, Default)]
pub struct LivenessRegistryOptions {
    /// `None`: the system clock.
    pub clock: Option<Rc<dyn Clock>>,
    /// The adapters' answer to "is this task's work still running?"; settable later ([`LivenessRegistry::set_probe`]).
    pub probe: Option<TaskLivenessProbe>,
}

/// An empty registry. It calls the probe with no borrow of its own state held, so a probe may read the registry back.
pub fn create_liveness_registry(options: LivenessRegistryOptions) -> Rc<dyn LivenessRegistry> {
    let _ = options;
    todo!()
}
