//! Port of apps/daemon/src/agent-host/support/workspace-snapshots.ts
//!
//! What every list of a provider's per-cwd overlays keeps.

/// At most this many per-cwd overlays are retained per provider.
pub const MAX_WORKSPACE_SNAPSHOTS: usize = 16;

/// A probe that comes back empty never blanks a non-empty cached list. Asked per list: a transient failure recovers to `[]` in one (an `EACCES` on a
/// skills dir, a `skills/list` timeout) while the others are still good.
pub fn keep_non_empty<T: Clone>(next: Vec<T>, previous: Option<&[T]>) -> Vec<T> {
    if next.is_empty() { previous.unwrap_or_default().to_vec() } else { next }
}
