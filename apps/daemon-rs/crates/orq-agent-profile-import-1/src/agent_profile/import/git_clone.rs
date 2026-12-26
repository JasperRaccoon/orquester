//! Port of apps/daemon/src/agent-profile/import/git-clone.ts
//!
//! Agent profile imports: the default `git clone` (spec §6): argv only (no shell), a shallow single-branch clone with no tags and
//! `core.symlinks=false`, the agent-CLI environment (no daemon secrets) plus git's no-prompt switches, a protocol allowlist, and a
//! deadline after which the process group is killed.
//!
//! With `core.symlinks=false` git checks a repository symlink out as a small file holding the link's target. So that the scan can see
//! (and refuse) it, every path the index records as a symlink (mode 120000) is turned back into a symlink after the clone. Nothing in
//! the import code ever follows one.
use rt::LocalBoxFuture;
use std::rc::Rc;

/// Clones a URL (at a ref, a branch or tag, when given) into a destination that must not exist yet: `(url, ref, dest, options)`.
/// Callers fill `timeout_ms` only; a wrapper around [`git_clone`] may set the rest.
pub type GitCloneFn = Rc<dyn Fn(String, Option<String>, String, GitCloneOptions) -> LocalBoxFuture<'static, rt::Result<()>>>;

/// [`git_clone`]'s options.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct GitCloneOptions {
    pub timeout_ms: i64,
    /// `GIT_ALLOW_PROTOCOL`; `https:ssh` by default. Tests widen it to `file` for a local bare repo.
    pub allow_protocols: Option<String>,
    /// The git binary; `git` on the session PATH by default.
    pub bin: Option<String>,
}

/// Longest git detail an error carries (UTF-16 units).
const DETAIL_MAX: usize = 1000;

/// The default [`GitCloneFn`]. Every failure is a 400 `IMPORT_FAILED` with git's redacted stderr.
pub async fn git_clone(url: &str, r#ref: Option<&str>, dest: &str, options: GitCloneOptions) -> rt::Result<()> {
    todo!()
}

/// [`git_clone`] as the [`GitCloneFn`] the import stores default to.
pub fn default_git_clone() -> GitCloneFn {
    Rc::new(|url, r#ref, dest, options| Box::pin(async move { git_clone(&url, r#ref.as_deref(), &dest, options).await }))
}
