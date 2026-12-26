//! Port of apps/daemon/src/agent-host/checkpoints/refs.ts
//!
//! Checkpoint ref naming (spec §5.4).
//!
//! One hidden ref per turn: `refs/orquester/checkpoints/<base64url(threadId)>/turn/<n>`. The namespace is deliberately outside `refs/heads`,
//! `refs/remotes`, `refs/notes` and `HEAD`, which is exactly the set git's default `core.logAllRefUpdates` writes a reflog for, so a capture
//! never appears in the user's visible reflog either.
//!
//! Ported from T3 Code (MIT): apps/server/src/checkpointing/Utils.ts
use rt::Result;

const CHECKPOINT_REFS_PREFIX: &str = "refs/orquester/checkpoints";

/// The per-thread ref namespace. base64url keeps every thread id, which may contain characters git refuses in a ref name, inside the tiny
/// alphabet `[A-Za-z0-9_-]`, and stays reversible. A `TypeError` for an empty thread id.
pub fn checkpoint_ref_namespace(thread_id: &str) -> Result<String> {
    todo!()
}

/// The ref holding the tree captured at the boundary of turn `turn_count`. A `TypeError` for an empty thread id, or a count that is negative
/// or not a safe integer.
pub fn checkpoint_ref_for_thread_turn(thread_id: &str, turn_count: i64) -> Result<String> {
    todo!()
}

/// The turn count a ref of this thread names, or `None` when the ref is not one of ours. Nothing is trusted: a ref under the prefix with a
/// non-numeric, negative or padded tail is ignored rather than parsed loosely, so a stray ref someone wrote by hand can never be mistaken for
/// a checkpoint. A `TypeError` for an empty thread id.
pub fn turn_count_from_checkpoint_ref(thread_id: &str, r#ref: &str) -> Result<Option<i64>> {
    todo!()
}
