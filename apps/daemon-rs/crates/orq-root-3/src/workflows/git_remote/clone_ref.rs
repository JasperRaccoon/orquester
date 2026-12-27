//! Port of apps/daemon/src/workflows/git-remote/clone-ref.ts
//!
//! Cloning at a ref (spec §5.10): a temp workflow project is cloned at the workflow's or the git trigger's sha/branch/tag. Pure
//! argument building, so the transport code stays in AccountsService and every step is testable with a fake exec.
use indexmap::IndexSet;
use rt::json::Value;
use rt::str16;

/// Longest ref a request may name (UTF-16 units).
const MAX_CLONE_REF_LENGTH: usize = 250;

/// Default ceiling on a whole clone (every step it takes).
pub const DEFAULT_CLONE_TIMEOUT_MS: i64 = 10 * 60_000;

/// Why `ref` (a request's raw value) may not name a clone ref, or `None` when it may.
pub fn clone_ref_problem(r#ref: &Value) -> Option<String> {
    let Some(r#ref) = r#ref.as_str().filter(|text| !text.is_empty()) else {
        return Some("The ref must be a non-empty string.".to_owned());
    };
    if str16::len(r#ref) > MAX_CLONE_REF_LENGTH {
        return Some(format!("The ref may be at most {MAX_CLONE_REF_LENGTH} characters."));
    }
    if r#ref.starts_with('-') {
        return Some("The ref may not start with '-'.".to_owned());
    }
    if rt::re!(r"[\s\u0000-\u001f\u007f]").test(r#ref) {
        return Some("The ref may not contain whitespace or control characters.".to_owned());
    }
    None
}

/// A full commit id (SHA-1 or SHA-256): cloned, then checked out detached.
pub fn is_full_sha(r#ref: &str) -> bool {
    rt::re!(r"^(?:[0-9a-f]{40}|[0-9a-f]{64})$", "i").test(r#ref)
}

/// A ref that may be an abbreviated commit id: tried as a branch/tag first, then as a commit.
pub fn may_be_abbreviated_sha(r#ref: &str) -> bool {
    rt::re!(r"^[0-9a-f]{7,63}$", "i").test(r#ref) && !is_full_sha(r#ref)
}

/// The `git clone` arguments (after any `-c` config): `--branch <ref>` for a branch or tag name, nothing for a commit (checked out
/// after the clone). The URL follows `--`.
pub fn clone_args(url: &str, dest_name: &str, r#ref: Option<&str>) -> Vec<String> {
    let mut args = vec!["clone"];
    if let Some(name) = r#ref.filter(|name| !is_full_sha(name)) {
        args.extend(["--branch", name]);
    }
    args.extend(["--", url, dest_name]);
    args.into_iter().map(str::to_owned).collect()
}

/// True when a `clone --branch` failed because the remote has no such branch or tag.
pub fn is_missing_remote_ref(stderr: &str) -> bool {
    rt::re!(r"Remote branch .* not found|couldn't find remote ref|not found in upstream", "i").test(stderr)
}

/// The one full sha an `ls-remote` listing holds that starts with `prefix` (case-insensitive), or `None`: none, or two different
/// commits sharing the abbreviation.
pub fn resolve_abbreviated_sha(ls_remote_output: &str, prefix: &str) -> Option<String> {
    let wanted = prefix.to_lowercase();
    let mut found = IndexSet::new();
    for line in ls_remote_output.split('\n') {
        let sha = str16::trim(line.split('\t').next().unwrap_or("")).to_lowercase();
        if is_full_sha(&sha) && sha.starts_with(&wanted) {
            found.insert(sha);
        }
    }
    if found.len() == 1 { found.pop() } else { None }
}

#[cfg(test)]
#[path = "clone_ref_test.rs"]
mod clone_ref_test;
