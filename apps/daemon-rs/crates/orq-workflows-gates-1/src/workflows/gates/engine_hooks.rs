//! Port of apps/daemon/src/workflows/gates/engine-hooks.ts
//!
//! Gates (spec 2026-11-10 §6.2, §7.5): the small rules the engine's walk applies to gate blocks. A disabled or pinned gate's handle is
//! `pass_through_handle` / `pinned_handle` in the API package (shared with agent outcomes).
use orq_api_5::api_pkg::WorkflowGateState;

/// Why the overlap policy skipped or queued a fire, when an active run of the workflow waits on a gate (§6.2).
pub fn overlap_skip_detail(gate: Option<&WorkflowGateState>) -> Option<String> {
    gate.map(|gate| format!("previous run is waiting on gate “{}”", gate.question))
}
