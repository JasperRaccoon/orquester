//! Port of apps/daemon/src/repo-id.ts

/// What one read of a checkout's `.git`/config yields: its `repo_id` and the raw `origin` URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoInfo {
    /// The value behind `ProjectSummary.repoId` (see [`detect_repo_info`]).
    pub repo_id: String,
    /// The `url` of `[remote "origin"]` exactly as configured. It MAY carry credentials, so it never leaves the daemon as is
    /// ([`remote_repo_fields`] strips them). Present even when `repo_id` fell back to the checkout's path because the URL's authority is
    /// ambiguous.
    pub origin_url: Option<String>,
}

/// The `ProjectSummary` remote fields of [`remote_repo_fields`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteRepoFields {
    pub repo_key: String,
    pub repo_name: String,
    pub clone_url: String,
}

/// Best-effort identity of the git repository a project directory belongs to: the value behind `ProjectSummary.repoId`, which clients use
/// to group projects that are checkouts of one repo (sibling clones, `git worktree` worktrees).
///
/// 1. the `origin` remote URL, normalized (sibling clones share it wherever they live; skipped when [`normalize_git_url`] finds the URL
///    ambiguous);
/// 2. the realpathed root of the main checkout (a linked worktree's `gitdir:` resolves through `<repo>/.git/worktrees/<name>`): local-only
///    repos;
/// 3. `None`: not a git checkout, or unreadable; the project groups on its own.
///
/// Reads `.git`/`config` directly instead of spawning `git`: this runs for every project on every workspace listing.
pub async fn detect_repo_info(project_dir: &str) -> Option<RepoInfo> {
    todo!()
}

/// The `ProjectSummary` remote fields for an `origin` URL: `repo_key_of`, `repo_display_name` and `strip_url_credentials`. `None` (all
/// three omitted) when the URL is no parseable remote (a local path, `file://`), or when stripping cannot prove the result
/// credential-free (a malformed userinfo with an unencoded `@`, `/`, `?` or `#`), so a secret never reaches a response through any of them.
pub fn remote_repo_fields(origin_url: &str) -> Option<RemoteRepoFields> {
    todo!()
}

/// The first `url` of `[remote "origin"]` in a git config, without spawning git. Values follow git's syntax: double quotes group (and
/// protect `#`/`;`), backslash escapes, an unquoted `#`/`;` starts a comment. `insteadOf` rewrites and `pushurl` are not applied.
pub fn parse_origin_url(config: Option<&str>) -> Option<String> {
    todo!()
}

/// Collapse the URL forms git accepts for one repo onto a single key: protocol and `user@` are dropped, the host is lowercased, the
/// scp-like `host:path` colon becomes a slash, and a trailing `.git`/slash is stripped. The path keeps its case.
///
/// `None` for a `scheme://` URL whose authority is ambiguous (an `@` still left after the userinfo is dropped, e.g. a password holding an
/// unencoded `/`), since any key derived from it could carry part of a secret.
pub fn normalize_git_url(url: &str) -> Option<String> {
    todo!()
}
