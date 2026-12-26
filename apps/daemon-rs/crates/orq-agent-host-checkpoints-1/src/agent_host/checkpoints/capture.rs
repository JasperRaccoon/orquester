//! Port of apps/daemon/src/agent-host/checkpoints/capture.ts
//!
//! Checkpoints: capturing one tree into a hidden ref (spec §5.4).
//!
//! The whole capture runs against an **isolated temporary index** placed inside the repository's git common dir (not `TMPDIR`, so it shares
//! the object store and survives `ProtectSystem=strict`), with a fixed author/committer identity so a capture never depends on the user's git
//! config. The user's index, HEAD, branches, stash and visible reflog are never written.
//!
//! `git add -A` → `git write-tree` → `git commit-tree` → `git update-ref`.
//!
//! Ported from T3 Code (MIT): apps/server/src/vcs/GitVcsDriver.ts
use orq_agent_host_orchestration_1::agent_host::checkpoints::git::GitRunner;
use rt::Result;

/// [`capture_checkpoint`]'s input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureInput {
    pub cwd: String,
    /// The full ref name to publish, from `checkpoint_ref_for_thread_turn`.
    pub r#ref: String,
}

/// True when `cwd` sits inside a git work tree. A non-git project skips silently: a missing directory, no git binary, a hung probe all mean
/// "no checkpoints here", never "fail the turn".
pub async fn is_inside_work_tree(runner: &dyn GitRunner, cwd: &str) -> bool {
    todo!()
}

/// The commit a checkpoint ref points at, or `None` when the ref is absent.
pub async fn resolve_checkpoint_commit(runner: &dyn GitRunner, cwd: &str, r#ref: &str) -> Result<Option<String>> {
    todo!()
}

/// Capture the working tree (tracked + staged + untracked-nonignored) into `input.ref`. Ignored files are never staged: `-A` respects
/// `.gitignore`, so a checkpoint is exactly what the diff shows.
///
/// The temporary index is removed at the end, so the caller must not drop this future half way: run it inside `rt::spawn`.
pub async fn capture_checkpoint(runner: &dyn GitRunner, input: CaptureInput) -> Result<()> {
    todo!()
}
