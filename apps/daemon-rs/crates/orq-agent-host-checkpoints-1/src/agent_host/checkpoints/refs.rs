//! Port of apps/daemon/src/agent-host/checkpoints/refs.ts
//!
//! Checkpoint ref naming (spec §5.4).
//!
//! One hidden ref per turn: `refs/orquester/checkpoints/<base64url(threadId)>/turn/<n>`. The namespace is deliberately outside `refs/heads`,
//! `refs/remotes`, `refs/notes` and `HEAD`, which is exactly the set git's default `core.logAllRefUpdates` writes a reflog for, so a capture
//! never appears in the user's visible reflog either.
//!
//! Ported from T3 Code (MIT): apps/server/src/checkpointing/Utils.ts
use rt::{Error, Result, base64};

const CHECKPOINT_REFS_PREFIX: &str = "refs/orquester/checkpoints";
/// `Number.MAX_SAFE_INTEGER`: a ref's `turn/<n>` is a non-negative safe integer.
pub(super) const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// The per-thread ref namespace. base64url keeps every thread id, which may contain characters git refuses in a ref name, inside the tiny
/// alphabet `[A-Za-z0-9_-]`, and stays reversible. A `TypeError` for an empty thread id.
pub fn checkpoint_ref_namespace(thread_id: &str) -> Result<String> {
    if thread_id.is_empty() {
        return Err(Error::type_error("checkpoint ref: threadId must not be empty"));
    }
    Ok(format!("{CHECKPOINT_REFS_PREFIX}/{}", base64::encode_url(thread_id)))
}

/// The ref holding the tree captured at the boundary of turn `turn_count`. A `TypeError` for an empty thread id, or a count that is negative
/// or not a safe integer.
pub fn checkpoint_ref_for_thread_turn(thread_id: &str, turn_count: i64) -> Result<String> {
    if !(0..=MAX_SAFE_INTEGER).contains(&turn_count) {
        return Err(Error::type_error(format!("checkpoint ref: turnCount must be a non-negative integer ({turn_count})")));
    }
    Ok(format!("{}/turn/{turn_count}", checkpoint_ref_namespace(thread_id)?))
}

/// The turn count a ref of this thread names, or `None` when the ref is not one of ours. Nothing is trusted: a ref under the prefix with a
/// non-numeric, negative or padded tail is ignored rather than parsed loosely, so a stray ref someone wrote by hand can never be mistaken for
/// a checkpoint. A `TypeError` for an empty thread id.
pub fn turn_count_from_checkpoint_ref(thread_id: &str, r#ref: &str) -> Result<Option<i64>> {
    let prefix = format!("{}/turn/", checkpoint_ref_namespace(thread_id)?);
    let Some(tail) = r#ref.strip_prefix(&prefix) else { return Ok(None) };
    if !rt::re!("^(?:0|[1-9][0-9]*)$").test(tail) {
        return Ok(None);
    }
    Ok(tail.parse().ok().filter(|count| *count <= MAX_SAFE_INTEGER))
}

#[cfg(test)]
#[path = "refs_test.rs"]
mod refs_test;
