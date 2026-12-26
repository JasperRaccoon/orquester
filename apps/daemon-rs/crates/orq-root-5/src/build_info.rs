//! Port of apps/daemon/src/build-info.ts
//!
//! The version and git commit the daemon runs, read once at boot for `GET /api/info`.
//!
//! The version is the repository's root package.json. The commit comes from the checkout's git metadata, read as files (HEAD, loose
//! ref, packed-refs; a linked worktree's `.git` file and `commondir` followed) without spawning git; a tree without `.git` falls back to
//! the stamp `./deploy.sh` writes at the repository root ([`VERSION_STAMP_FILE`]). Anything unreadable is `None`.
//!
//! Also the build of the web app the daemon serves ([`read_web_build`]), which can differ from the daemon's commit: a checkout committed
//! or pulled without rebuilding its web dist.
use serde::{Deserialize, Serialize};

/// Written by deploy/lib/remote-update.sh: `{ "commit": "<sha>", "version": "…", "deployedAt": "…" }`.
pub const VERSION_STAMP_FILE: &str = ".orquester-version.json";

/// What the daemon runs; `None`: cannot be told.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildInfo {
    pub version: Option<String>,
    pub commit: Option<String>,
}

/// The nearest directory at or above `start` whose package.json is the `orquester` workspace root.
pub fn find_repo_root(start: &str) -> Option<String> {
    todo!()
}

/// The git directory of a checkout: `.git` itself, or the one a linked worktree's `.git` file names.
pub fn git_dir_of(root: &str) -> Option<String> {
    todo!()
}

/// The repository's shared git dir (branches, packed-refs, config): a linked worktree's `commondir`, else `git_dir`.
pub fn git_common_dir_of(git_dir: &str) -> String {
    todo!()
}

/// The commit HEAD points at, read from the git files; `None` when it cannot be told.
pub fn read_git_commit(root: &str) -> Option<String> {
    todo!()
}

/// The version and commit of the checkout at `root` (git first, then the deploy's stamp).
pub fn read_build_info(root: Option<&str>) -> BuildInfo {
    todo!()
}

/// The root of the checkout this daemon runs from (looked for upwards from its shipped `assets`, TS: from this module); `None` outside
/// one.
pub fn daemon_repo_root() -> Option<String> {
    todo!()
}

/// The running daemon's build info, from the checkout it runs from.
pub fn daemon_build_info() -> BuildInfo {
    todo!()
}

/// Written by the web build (`packages/ui/vite/build-id.ts`, keep the name in step): the page's own build id.
pub const WEB_BUILD_ID_FILE: &str = "build-id";

/// The build of the web app in `web_dir` (its `build-id`), or `None` when there is none or it is not a short commit. Read per call, not
/// cached: a dev checkout rebuilds its dist under a running daemon.
pub async fn read_web_build(web_dir: &str) -> Option<String> {
    todo!()
}
