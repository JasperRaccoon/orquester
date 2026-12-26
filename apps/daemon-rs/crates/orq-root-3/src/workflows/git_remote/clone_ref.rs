//! Port of apps/daemon/src/workflows/git-remote/clone-ref.ts
//!
//! Cloning at a ref (spec §5.10): a temp workflow project is cloned at the workflow's or the git trigger's sha/branch/tag. Pure
//! argument building, so the transport code stays in AccountsService and every step is testable with a fake exec.
use rt::json::Value;

/// Longest ref a request may name (UTF-16 units).
const MAX_CLONE_REF_LENGTH: usize = 250;

/// Default ceiling on a whole clone (every step it takes).
pub const DEFAULT_CLONE_TIMEOUT_MS: i64 = 10 * 60_000;

/// Why `ref` (a request's raw value) may not name a clone ref, or `None` when it may.
pub fn clone_ref_problem(r#ref: &Value) -> Option<String> {
    todo!("{ref}")
}

/// A full commit id (SHA-1 or SHA-256): cloned, then checked out detached.
pub fn is_full_sha(r#ref: &str) -> bool {
    todo!("{ref}")
}

/// A ref that may be an abbreviated commit id: tried as a branch/tag first, then as a commit.
pub fn may_be_abbreviated_sha(r#ref: &str) -> bool {
    todo!("{ref}")
}

/// The `git clone` arguments (after any `-c` config): `--branch <ref>` for a branch or tag name, nothing for a commit (checked out
/// after the clone). The URL follows `--`.
pub fn clone_args(url: &str, dest_name: &str, r#ref: Option<&str>) -> Vec<String> {
    todo!("{url} {dest_name} {ref:?}")
}

/// True when a `clone --branch` failed because the remote has no such branch or tag.
pub fn is_missing_remote_ref(stderr: &str) -> bool {
    todo!("{stderr}")
}

/// The one full sha an `ls-remote` listing holds that starts with `prefix` (case-insensitive), or `None`: none, or two different
/// commits sharing the abbreviation.
pub fn resolve_abbreviated_sha(ls_remote_output: &str, prefix: &str) -> Option<String> {
    todo!("{} {prefix}", ls_remote_output.len())
}
